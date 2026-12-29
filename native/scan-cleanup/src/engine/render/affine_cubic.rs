use super::*;

/// Catmull-Rom (`a = -0.5`) weights for the four taps around a sample whose
/// fractional offset past its second tap is `t`.
#[inline(always)]
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        0.5 * (-t3 + 2.0 * t2 - t),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + t),
        0.5 * (t3 - t2),
    ]
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
unsafe fn catmull_rom_weights_x4_neon(
    t: std::arch::aarch64::float32x4_t,
) -> [std::arch::aarch64::float32x4_t; 4] {
    use std::arch::aarch64::*;
    let half = vdupq_n_f32(0.5);
    let two = vdupq_n_f32(2.0);
    let three = vdupq_n_f32(3.0);
    let neg_three = vdupq_n_f32(-3.0);
    let four = vdupq_n_f32(4.0);
    let five = vdupq_n_f32(5.0);
    let t2 = vmulq_f32(t, t);
    let t3 = vmulq_f32(t2, t);
    let w0 = vmulq_f32(
        half,
        vsubq_f32(vaddq_f32(vnegq_f32(t3), vmulq_f32(two, t2)), t),
    );
    let w1 = vmulq_f32(
        half,
        vaddq_f32(vsubq_f32(vmulq_f32(three, t3), vmulq_f32(five, t2)), two),
    );
    let w2 = vmulq_f32(
        half,
        vaddq_f32(vaddq_f32(vmulq_f32(neg_three, t3), vmulq_f32(four, t2)), t),
    );
    let w3 = vmulq_f32(half, vsubq_f32(t3, t2));
    [w0, w1, w2, w3]
}

/// Evaluates horizontal Catmull-Rom dot product for 4 pixels at once given
/// their 4-byte rows `r[0..4]` packed as `[u32; 4]` and SoA `wx = [wx0..wx3]`.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
unsafe fn eval_horiz_4px_neon(
    packed: [u32; 4],
    wx: [std::arch::aarch64::float32x4_t; 4],
) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;
    let v = vreinterpretq_u8_u32(vld1q_u32(packed.as_ptr()));
    let evens = vget_low_u8(vuzp1q_u8(v, v));
    let odds = vget_low_u8(vuzp2q_u8(v, v));
    let c01 = vmovl_u8(vuzp1_u8(evens, odds));
    let c23 = vmovl_u8(vuzp2_u8(evens, odds));
    let col0 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(c01)));
    let col1 = vcvtq_f32_u32(vmovl_high_u16(c01));
    let col2 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(c23)));
    let col3 = vcvtq_f32_u32(vmovl_high_u16(c23));
    let h0 = vmulq_f32(wx[0], col0);
    let h1 = vmulq_f32(wx[1], col1);
    let h2 = vmulq_f32(wx[2], col2);
    let h3 = vmulq_f32(wx[3], col3);
    vaddq_f32(vaddq_f32(vaddq_f32(h0, h1), h2), h3)
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
unsafe fn f32x4_round_to_u8x4_neon(v: std::arch::aarch64::float32x4_t) -> [u8; 4] {
    use std::arch::aarch64::*;
    let clamped = vmaxq_f32(
        vminq_f32(vaddq_f32(v, vdupq_n_f32(0.5)), vdupq_n_f32(255.0)),
        vdupq_n_f32(0.0),
    );
    let u32s = vcvtq_u32_f32(clamped);
    let u16s = vqmovn_u32(u32s);
    let u8s = vqmovn_u16(vcombine_u16(u16s, u16s));
    vget_lane_u32::<0>(vreinterpret_u32_u8(u8s)).to_ne_bytes()
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn eval_cubic_gray_4x4_x4_neon(
    r0: [u32; 4],
    r1: [u32; 4],
    r2: [u32; 4],
    r3: [u32; 4],
    tx: [f32; 4],
    ty: [f32; 4],
    is_continuous: bool,
) -> [u8; 4] {
    use std::arch::aarch64::*;
    let wx = catmull_rom_weights_x4_neon(vld1q_f32(tx.as_ptr()));
    let wy = catmull_rom_weights_x4_neon(vld1q_f32(ty.as_ptr()));
    let h0 = eval_horiz_4px_neon(r0, wx);
    let h1 = eval_horiz_4px_neon(r1, wx);
    let h2 = eval_horiz_4px_neon(r2, wx);
    let h3 = eval_horiz_4px_neon(r3, wx);
    let acc0 = vmulq_f32(wy[0], h0);
    let acc1 = vaddq_f32(acc0, vmulq_f32(wy[1], h1));
    let acc2 = vaddq_f32(acc1, vmulq_f32(wy[2], h2));
    let acc = vaddq_f32(acc2, vmulq_f32(wy[3], h3));
    let mut out = f32x4_round_to_u8x4_neon(acc);
    if is_continuous {
        for k in 0..4 {
            let b1 = r1[k].to_ne_bytes();
            let b2 = r2[k].to_ne_bytes();
            let (a, b, c, d) = (b1[1], b1[2], b2[1], b2[2]);
            out[k] = out[k].clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d));
        }
    }
    out
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn catmull_rom_weights_x4_sse2(
    t: std::arch::x86_64::__m128,
) -> [std::arch::x86_64::__m128; 4] {
    use std::arch::x86_64::*;
    let half = _mm_set1_ps(0.5);
    let two = _mm_set1_ps(2.0);
    let three = _mm_set1_ps(3.0);
    let neg_three = _mm_set1_ps(-3.0);
    let four = _mm_set1_ps(4.0);
    let five = _mm_set1_ps(5.0);
    let t2 = _mm_mul_ps(t, t);
    let t3 = _mm_mul_ps(t2, t);
    let neg_t3 = _mm_sub_ps(_mm_setzero_ps(), t3);
    let w0 = _mm_mul_ps(half, _mm_sub_ps(_mm_add_ps(neg_t3, _mm_mul_ps(two, t2)), t));
    let w1 = _mm_mul_ps(
        half,
        _mm_add_ps(_mm_sub_ps(_mm_mul_ps(three, t3), _mm_mul_ps(five, t2)), two),
    );
    let w2 = _mm_mul_ps(
        half,
        _mm_add_ps(
            _mm_add_ps(_mm_mul_ps(neg_three, t3), _mm_mul_ps(four, t2)),
            t,
        ),
    );
    let w3 = _mm_mul_ps(half, _mm_sub_ps(t3, t2));
    [w0, w1, w2, w3]
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn eval_horiz_4px_sse2(
    packed: [u32; 4],
    wx: [std::arch::x86_64::__m128; 4],
) -> std::arch::x86_64::__m128 {
    use std::arch::x86_64::*;
    let p0 = packed[0].to_ne_bytes();
    let p1 = packed[1].to_ne_bytes();
    let p2 = packed[2].to_ne_bytes();
    let p3 = packed[3].to_ne_bytes();
    let col0 = _mm_cvtepi32_ps(_mm_set_epi32(
        i32::from(p3[0]),
        i32::from(p2[0]),
        i32::from(p1[0]),
        i32::from(p0[0]),
    ));
    let col1 = _mm_cvtepi32_ps(_mm_set_epi32(
        i32::from(p3[1]),
        i32::from(p2[1]),
        i32::from(p1[1]),
        i32::from(p0[1]),
    ));
    let col2 = _mm_cvtepi32_ps(_mm_set_epi32(
        i32::from(p3[2]),
        i32::from(p2[2]),
        i32::from(p1[2]),
        i32::from(p0[2]),
    ));
    let col3 = _mm_cvtepi32_ps(_mm_set_epi32(
        i32::from(p3[3]),
        i32::from(p2[3]),
        i32::from(p1[3]),
        i32::from(p0[3]),
    ));
    let h0 = _mm_mul_ps(wx[0], col0);
    let h1 = _mm_mul_ps(wx[1], col1);
    let h2 = _mm_mul_ps(wx[2], col2);
    let h3 = _mm_mul_ps(wx[3], col3);
    _mm_add_ps(_mm_add_ps(_mm_add_ps(h0, h1), h2), h3)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn f32x4_round_to_u8x4_sse2(v: std::arch::x86_64::__m128) -> [u8; 4] {
    use std::arch::x86_64::*;
    let clamped = _mm_max_ps(
        _mm_min_ps(_mm_add_ps(v, _mm_set1_ps(0.5)), _mm_set1_ps(255.0)),
        _mm_setzero_ps(),
    );
    let ints = _mm_cvttps_epi32(clamped);
    let mut tmp = [0i32; 4];
    _mm_storeu_si128(tmp.as_mut_ptr().cast(), ints);
    [tmp[0] as u8, tmp[1] as u8, tmp[2] as u8, tmp[3] as u8]
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn eval_cubic_gray_4x4_x4_sse2(
    r0: [u32; 4],
    r1: [u32; 4],
    r2: [u32; 4],
    r3: [u32; 4],
    tx: [f32; 4],
    ty: [f32; 4],
    is_continuous: bool,
) -> [u8; 4] {
    use std::arch::x86_64::*;
    let wx = catmull_rom_weights_x4_sse2(_mm_loadu_ps(tx.as_ptr()));
    let wy = catmull_rom_weights_x4_sse2(_mm_loadu_ps(ty.as_ptr()));
    let h0 = eval_horiz_4px_sse2(r0, wx);
    let h1 = eval_horiz_4px_sse2(r1, wx);
    let h2 = eval_horiz_4px_sse2(r2, wx);
    let h3 = eval_horiz_4px_sse2(r3, wx);
    let acc0 = _mm_mul_ps(wy[0], h0);
    let acc1 = _mm_add_ps(acc0, _mm_mul_ps(wy[1], h1));
    let acc2 = _mm_add_ps(acc1, _mm_mul_ps(wy[2], h2));
    let acc = _mm_add_ps(acc2, _mm_mul_ps(wy[3], h3));
    let mut out = f32x4_round_to_u8x4_sse2(acc);
    if is_continuous {
        for k in 0..4 {
            let b1 = r1[k].to_ne_bytes();
            let b2 = r2[k].to_ne_bytes();
            let (a, b, c, d) = (b1[1], b1[2], b2[1], b2[2]);
            out[k] = out[k].clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d));
        }
    }
    out
}

/// Computes one horizontally interpolated Catmull-Rom row into `out` in exact
/// left-to-right IEEE-754 `f32` order without FMA.
#[inline]
#[allow(clippy::too_many_arguments)]
fn compute_horiz_cubic_row(
    src_row_ptr: *const u8,
    x_first: &[usize],
    wx0: &[f32],
    wx1: &[f32],
    wx2: &[f32],
    wx3: &[f32],
    out: &mut [f32],
) {
    let n = out.len();
    debug_assert_eq!(x_first.len(), n);
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use std::arch::aarch64::*;
        while i + 4 <= n {
            let packed = [
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i]) as *const [u8; 4])),
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i + 1]) as *const [u8; 4])),
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i + 2]) as *const [u8; 4])),
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i + 3]) as *const [u8; 4])),
            ];
            let wx = [
                vld1q_f32(wx0.as_ptr().add(i)),
                vld1q_f32(wx1.as_ptr().add(i)),
                vld1q_f32(wx2.as_ptr().add(i)),
                vld1q_f32(wx3.as_ptr().add(i)),
            ];
            vst1q_f32(out.as_mut_ptr().add(i), eval_horiz_4px_neon(packed, wx));
            i = i.wrapping_add(4);
        }
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::*;
        while i + 4 <= n {
            let packed = [
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i]) as *const [u8; 4])),
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i + 1]) as *const [u8; 4])),
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i + 2]) as *const [u8; 4])),
                u32::from_ne_bytes(*(src_row_ptr.add(x_first[i + 3]) as *const [u8; 4])),
            ];
            let wx = [
                _mm_loadu_ps(wx0.as_ptr().add(i)),
                _mm_loadu_ps(wx1.as_ptr().add(i)),
                _mm_loadu_ps(wx2.as_ptr().add(i)),
                _mm_loadu_ps(wx3.as_ptr().add(i)),
            ];
            _mm_storeu_ps(out.as_mut_ptr().add(i), eval_horiz_4px_sse2(packed, wx));
            i = i.wrapping_add(4);
        }
    }
    while i < n {
        // SAFETY: caller verified `x_first[i] + 4 <= source_width`.
        let r = unsafe { *(src_row_ptr.add(x_first[i]) as *const [u8; 4]) };
        out[i] = wx0[i] * f32::from(r[0])
            + wx1[i] * f32::from(r[1])
            + wx2[i] * f32::from(r[2])
            + wx3[i] * f32::from(r[3]);
        i = i.wrapping_add(1);
    }
}

/// Combines 4 horizontally-interpolated rows vertically in exact non-FMA
/// left-to-right IEEE-754 order into `out`.
#[inline]
fn combine_vertical_bilevel_row(
    h0: &[f32],
    h1: &[f32],
    h2: &[f32],
    h3: &[f32],
    wy: [f32; 4],
    out: &mut [u8],
) {
    let n = out.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use std::arch::aarch64::*;
        let wy0 = vdupq_n_f32(wy[0]);
        let wy1 = vdupq_n_f32(wy[1]);
        let wy2 = vdupq_n_f32(wy[2]);
        let wy3 = vdupq_n_f32(wy[3]);
        while i + 4 <= n {
            let v0 = vmulq_f32(wy0, vld1q_f32(h0.as_ptr().add(i)));
            let v1 = vmulq_f32(wy1, vld1q_f32(h1.as_ptr().add(i)));
            let v2 = vmulq_f32(wy2, vld1q_f32(h2.as_ptr().add(i)));
            let v3 = vmulq_f32(wy3, vld1q_f32(h3.as_ptr().add(i)));
            let acc = vaddq_f32(vaddq_f32(vaddq_f32(v0, v1), v2), v3);
            let bytes = f32x4_round_to_u8x4_neon(acc);
            *(out.as_mut_ptr().add(i) as *mut [u8; 4]) = bytes;
            i = i.wrapping_add(4);
        }
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::*;
        let wy0 = _mm_set1_ps(wy[0]);
        let wy1 = _mm_set1_ps(wy[1]);
        let wy2 = _mm_set1_ps(wy[2]);
        let wy3 = _mm_set1_ps(wy[3]);
        while i + 4 <= n {
            let v0 = _mm_mul_ps(wy0, _mm_loadu_ps(h0.as_ptr().add(i)));
            let v1 = _mm_mul_ps(wy1, _mm_loadu_ps(h1.as_ptr().add(i)));
            let v2 = _mm_mul_ps(wy2, _mm_loadu_ps(h2.as_ptr().add(i)));
            let v3 = _mm_mul_ps(wy3, _mm_loadu_ps(h3.as_ptr().add(i)));
            let acc = _mm_add_ps(_mm_add_ps(_mm_add_ps(v0, v1), v2), v3);
            let bytes = f32x4_round_to_u8x4_sse2(acc);
            *(out.as_mut_ptr().add(i) as *mut [u8; 4]) = bytes;
            i = i.wrapping_add(4);
        }
    }
    while i < n {
        let value = (((0.0f32 + wy[0] * h0[i]) + wy[1] * h1[i]) + wy[2] * h2[i]) + wy[3] * h3[i];
        out[i] = (value + 0.5) as u8;
        i = i.wrapping_add(1);
    }
}

/// Evaluates the 4x4 Catmull-Rom bicubic kernel on four 4-byte grayscale rows
/// (`r0..r3`) in exact left-to-right IEEE-754 `f32` order without FMA.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn eval_cubic_gray_4x4(
    r0: [u8; 4],
    r1: [u8; 4],
    r2: [u8; 4],
    r3: [u8; 4],
    wx: [f32; 4],
    wy: [f32; 4],
) -> u8 {
    use std::arch::aarch64::*;
    // SAFETY: aarch64 with NEON enabled; all arrays are fixed-size stack values.
    unsafe {
        let packed = [
            u32::from_ne_bytes(r0),
            u32::from_ne_bytes(r1),
            u32::from_ne_bytes(r2),
            u32::from_ne_bytes(r3),
        ];
        let v = vreinterpretq_u8_u32(vld1q_u32(packed.as_ptr()));
        // Transpose 4x4 bytes into columns:
        // evens = [r00,r02,r10,r12, r20,r22,r30,r32, ...]
        // odds  = [r01,r03,r11,r13, r21,r23,r31,r33, ...]
        let evens = vget_low_u8(vuzp1q_u8(v, v));
        let odds = vget_low_u8(vuzp2q_u8(v, v));
        // c01 = [r00,r10,r20,r30, r01,r11,r21,r31]
        // c23 = [r02,r12,r22,r32, r03,r13,r23,r33]
        let c01 = vmovl_u8(vuzp1_u8(evens, odds));
        let c23 = vmovl_u8(vuzp2_u8(evens, odds));
        let col0 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(c01)));
        let col1 = vcvtq_f32_u32(vmovl_high_u16(c01));
        let col2 = vcvtq_f32_u32(vmovl_u16(vget_low_u16(c23)));
        let col3 = vcvtq_f32_u32(vmovl_high_u16(c23));

        // Strict non-FMA left-to-right IEEE-754 multiply-add matching scalar.
        let h0 = vmulq_f32(vdupq_n_f32(wx[0]), col0);
        let h1 = vmulq_f32(vdupq_n_f32(wx[1]), col1);
        let h2 = vmulq_f32(vdupq_n_f32(wx[2]), col2);
        let h3 = vmulq_f32(vdupq_n_f32(wx[3]), col3);
        let h = vaddq_f32(vaddq_f32(vaddq_f32(h0, h1), h2), h3);
        let vy = vmulq_f32(vld1q_f32(wy.as_ptr()), h);
        let value = (((0.0f32 + vgetq_lane_f32::<0>(vy)) + vgetq_lane_f32::<1>(vy))
            + vgetq_lane_f32::<2>(vy))
            + vgetq_lane_f32::<3>(vy);
        (value + 0.5) as u8
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn eval_cubic_gray_4x4(
    r0: [u8; 4],
    r1: [u8; 4],
    r2: [u8; 4],
    r3: [u8; 4],
    wx: [f32; 4],
    wy: [f32; 4],
) -> u8 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is guaranteed on all x86_64 targets.
    unsafe {
        let col0 = _mm_cvtepi32_ps(_mm_set_epi32(
            i32::from(r3[0]),
            i32::from(r2[0]),
            i32::from(r1[0]),
            i32::from(r0[0]),
        ));
        let col1 = _mm_cvtepi32_ps(_mm_set_epi32(
            i32::from(r3[1]),
            i32::from(r2[1]),
            i32::from(r1[1]),
            i32::from(r0[1]),
        ));
        let col2 = _mm_cvtepi32_ps(_mm_set_epi32(
            i32::from(r3[2]),
            i32::from(r2[2]),
            i32::from(r1[2]),
            i32::from(r0[2]),
        ));
        let col3 = _mm_cvtepi32_ps(_mm_set_epi32(
            i32::from(r3[3]),
            i32::from(r2[3]),
            i32::from(r1[3]),
            i32::from(r0[3]),
        ));
        let h0 = _mm_mul_ps(_mm_set1_ps(wx[0]), col0);
        let h1 = _mm_mul_ps(_mm_set1_ps(wx[1]), col1);
        let h2 = _mm_mul_ps(_mm_set1_ps(wx[2]), col2);
        let h3 = _mm_mul_ps(_mm_set1_ps(wx[3]), col3);
        let h = _mm_add_ps(_mm_add_ps(_mm_add_ps(h0, h1), h2), h3);
        let vy = _mm_mul_ps(_mm_loadu_ps(wy.as_ptr()), h);
        let mut lanes = [0.0f32; 4];
        _mm_storeu_ps(lanes.as_mut_ptr(), vy);
        let value = (((0.0f32 + lanes[0]) + lanes[1]) + lanes[2]) + lanes[3];
        (value + 0.5) as u8
    }
}

#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "neon"),
    target_arch = "x86_64"
)))]
#[inline(always)]
fn eval_cubic_gray_4x4(
    r0: [u8; 4],
    r1: [u8; 4],
    r2: [u8; 4],
    r3: [u8; 4],
    wx: [f32; 4],
    wy: [f32; 4],
) -> u8 {
    let taps = [r0, r1, r2, r3];
    let mut value = 0.0f32;
    for (row, weight_y) in taps.iter().zip(wy) {
        let horizontal = wx[0] * f32::from(row[0])
            + wx[1] * f32::from(row[1])
            + wx[2] * f32::from(row[2])
            + wx[3] * f32::from(row[3]);
        value += weight_y * horizontal;
    }
    (value + 0.5) as u8
}

/// Computes the guaranteed interior `x` range `[x_lo..x_hi)` on row `y` where
/// `position_x` and `position_y` are finite and `first_x in left..=right-4`,
/// `first_y in top..=bottom-4`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn row_interior_x_range(
    width: usize,
    m00: f64,
    m01_cy: f64,
    m02: f64,
    m10: f64,
    m11_cy: f64,
    m12: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> (usize, usize) {
    if width == 0 || right - left < 4 || bottom - top < 4 {
        return (0, 0);
    }
    if !m00.is_finite()
        || !m01_cy.is_finite()
        || !m02.is_finite()
        || !m10.is_finite()
        || !m11_cy.is_finite()
        || !m12.is_finite()
    {
        return (0, 0);
    }
    let min_x = (left + 1) as f64;
    let max_x = (right - 2) as f64;
    let min_y = (top + 1) as f64;
    let max_y = (bottom - 2) as f64;

    let solve_axis = |slope: f64, offset: f64, lo_bound: f64, hi_bound: f64| -> (f64, f64) {
        if slope == 0.0 {
            if offset >= lo_bound && offset < hi_bound {
                (0.0, width as f64)
            } else {
                (1.0, 0.0)
            }
        } else {
            let t0 = (lo_bound - offset) / slope - 0.5;
            let t1 = (hi_bound - offset) / slope - 0.5;
            if slope > 0.0 {
                (t0, t1)
            } else {
                (t1, t0)
            }
        }
    };

    let (ax0, ax1) = solve_axis(m00, m01_cy + m02 - 0.5, min_x, max_x);
    let (ay0, ay1) = solve_axis(m10, m11_cy + m12 - 0.5, min_y, max_y);
    let lo_f = ax0.max(ay0).max(0.0);
    let hi_f = ax1.min(ay1).min(width as f64);
    if !lo_f.is_finite() || !hi_f.is_finite() || lo_f >= hi_f {
        return (0, 0);
    }

    let is_interior = |x: usize| -> bool {
        let cx = x as f64 + 0.5;
        let px = m00 * cx + m01_cy + m02 - 0.5;
        let py = m10 * cx + m11_cy + m12 - 0.5;
        if !px.is_finite() || !py.is_finite() {
            return false;
        }
        let fx = px.floor() as isize - 1;
        let fy = py.floor() as isize - 1;
        fx >= left && fx + 3 < right && fy >= top && fy + 3 < bottom
    };

    let mut lo = (lo_f.ceil() as usize).min(width);
    let mut hi = (hi_f.floor() as usize).min(width);
    // Tighten inward by up to 2 pixels to guarantee exact IEEE-754 agreement at
    // floating-point boundaries; monotonic affine evaluation guarantees every
    // pixel in `lo..hi` is strictly interior.
    while lo < hi && !is_interior(lo) {
        lo += 1;
    }
    while hi > lo && !is_interior(hi - 1) {
        hi -= 1;
    }
    if lo >= hi {
        return (0, 0);
    }
    (lo, hi)
}

/// Near the native grid, averaging four bilinear samples blurs even an
/// infinitesimal rotation. Interpolate once at each output pixel's centre,
/// limiting the negative lobes to the central four samples' range so that a
/// thin dark stroke cannot produce a bright halo on the paper beside it.
/// Enlarged B&W uses the original unbounded kernel before thresholding.
#[derive(Clone, Copy)]
enum CubicSampling {
    Continuous,
    Bilevel { paper: u8 },
}

impl CubicSampling {
    #[inline(always)]
    fn paper(self) -> u8 {
        match self {
            Self::Continuous => 255,
            Self::Bilevel { paper } => paper,
        }
    }
}

pub(super) struct CubicSampler {
    width: usize,
    height: usize,
    inverse: Affine,
    leaf: Rect,
    sampling: CubicSampling,
}

impl CubicSampler {
    pub(super) fn continuous(
        plan: &ComposedRenderPlan,
        mode: OutputMode,
        inverse: Affine,
    ) -> Option<Self> {
        // Keep exact integer crops and the low-pass filter for substantial
        // reductions. B&W and Mixed use their own threshold-sensitive planes.
        (matches!(mode, OutputMode::Grayscale | OutputMode::Color)
            && !plan.is_enlarged()
            && integer_translation(inverse).is_none()
            && !needs_minification_filter(inverse))
        .then(|| Self {
            width: plan.output_width(),
            height: plan.output_height(),
            inverse,
            leaf: plan.region(),
            sampling: CubicSampling::Continuous,
        })
    }

    pub(super) fn gray(&self, source: &GrayImage) -> GrayImage {
        let mut output = GrayImage::new(self.width, self.height, self.sampling.paper());
        self.render_gray(
            source.data(),
            source.width(),
            source.height(),
            source.stride(),
            output.data_mut(),
        );
        output
    }

    pub(super) fn rgb(&self, source: &RgbImage) -> RgbImage {
        let mut output = RgbImage::new(self.width, self.height, [255; 3]);
        self.render::<3>(
            source.data(),
            source.width(),
            source.height(),
            source.width(),
            output.data_mut(),
        );
        output
    }

    fn render_gray(
        &self,
        data: &[u8],
        source_width: usize,
        source_height: usize,
        stride: usize,
        output: &mut [u8],
    ) {
        let Self {
            inverse,
            leaf,
            width,
            sampling,
            ..
        } = *self;
        let source_width_i = source_width as isize;
        let source_height_i = source_height as isize;
        let left = (leaf.x.floor() as isize).clamp(0, source_width_i);
        let right = (leaf.right().ceil() as isize).clamp(left, source_width_i);
        let top = (leaf.y.floor() as isize).clamp(0, source_height_i);
        let bottom = (leaf.bottom().ceil() as isize).clamp(top, source_height_i);
        if width == 0 || left >= right || top >= bottom {
            return;
        }
        let max_needed = (bottom as usize - 1)
            .saturating_mul(stride)
            .saturating_add(right as usize);
        assert!(data.len() >= max_needed);

        let tap = |index: isize, first: isize, end: isize, limit: isize| match sampling {
            CubicSampling::Continuous => (first..end).contains(&index).then_some(index as usize),
            CubicSampling::Bilevel { .. } => (0..limit)
                .contains(&index)
                .then(|| index.clamp(first, end - 1) as usize),
        };
        let matrix = inverse.matrix;
        let (m00, m01, m02) = (matrix[0][0], matrix[0][1], matrix[0][2]);
        let (m10, m11, m12) = (matrix[1][0], matrix[1][1], matrix[1][2]);
        let paper = sampling.paper();
        let is_continuous = matches!(sampling, CubicSampling::Continuous);

        let eval_border_pixel = |position_x: f64, position_y: f64| -> Option<u8> {
            if !position_x.is_finite() || !position_y.is_finite() {
                return None;
            }
            let base_x = position_x.floor();
            let base_y = position_y.floor();
            let first_x = base_x as isize - 1;
            let first_y = base_y as isize - 1;
            let interior =
                first_x >= left && first_x + 3 < right && first_y >= top && first_y + 3 < bottom;
            let rows: [[u8; 4]; 4] = if interior {
                let origin = first_y as usize * stride + first_x as usize;
                [
                    *data[origin..].first_chunk::<4>().unwrap(),
                    *data[origin + stride..].first_chunk::<4>().unwrap(),
                    *data[origin + stride * 2..].first_chunk::<4>().unwrap(),
                    *data[origin + stride * 3..].first_chunk::<4>().unwrap(),
                ]
            } else {
                std::array::from_fn(|line| {
                    let sy = tap(first_y + line as isize, top, bottom, source_height_i);
                    std::array::from_fn(|column| {
                        let sx = tap(first_x + column as isize, left, right, source_width_i);
                        match (sx, sy) {
                            (Some(x), Some(y)) => data[y * stride + x],
                            _ => paper,
                        }
                    })
                })
            };
            if is_continuous {
                let a = rows[1][1];
                let b = rows[1][2];
                let c = rows[2][1];
                let d = rows[2][2];
                if a == b && a == c && a == d {
                    return Some(a);
                }
                let wx = catmull_rom_weights((position_x - base_x) as f32);
                let wy = catmull_rom_weights((position_y - base_y) as f32);
                let rounded = eval_cubic_gray_4x4(rows[0], rows[1], rows[2], rows[3], wx, wy);
                Some(rounded.clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d)))
            } else {
                let r0 = u32::from_ne_bytes(rows[0]);
                let p0 = rows[0][0];
                let rep = u32::from_ne_bytes([p0, p0, p0, p0]);
                if ((r0 ^ rep)
                    | (u32::from_ne_bytes(rows[1]) ^ rep)
                    | (u32::from_ne_bytes(rows[2]) ^ rep)
                    | (u32::from_ne_bytes(rows[3]) ^ rep))
                    == 0
                {
                    return Some(p0);
                }
                let wx = catmull_rom_weights((position_x - base_x) as f32);
                let wy = catmull_rom_weights((position_y - base_y) as f32);
                Some(eval_cubic_gray_4x4(
                    rows[0], rows[1], rows[2], rows[3], wx, wy,
                ))
            }
        };

        const BAND_ROWS: usize = 32;

        // Separable axis-aligned fast path (`m01 == 0 && m10 == 0`): precompute
        // column coordinates and SoA Catmull-Rom X weights once for the whole
        // image, cache horizontally-interpolated source rows across output rows
        // in each band, and run 4-wide SIMD vertical combination.
        if m01 == 0.0 && m10 == 0.0 && m00.is_finite() && m02.is_finite() {
            let mut x_lo = width;
            let mut x_hi = 0usize;
            for x in 0..width {
                let cx = x as f64 + 0.5;
                let px = m00 * cx + 0.0 + m02 - 0.5;
                if px.is_finite() {
                    let bx = px.floor();
                    let fx = bx as isize - 1;
                    if fx >= left && fx + 3 < right {
                        if x_lo == width {
                            x_lo = x;
                        }
                        x_hi = x + 1;
                    }
                }
            }
            let x_span_contiguous = x_lo < x_hi
                && (x_lo..x_hi).all(|x| {
                    let cx = x as f64 + 0.5;
                    let px = m00 * cx + 0.0 + m02 - 0.5;
                    if !px.is_finite() {
                        return false;
                    }
                    let fx = px.floor() as isize - 1;
                    fx >= left && fx + 3 < right
                });

            if x_span_contiguous {
                let span = x_hi - x_lo;
                let mut x_first = Vec::with_capacity(span);
                let mut wx0 = Vec::with_capacity(span);
                let mut wx1 = Vec::with_capacity(span);
                let mut wx2 = Vec::with_capacity(span);
                let mut wx3 = Vec::with_capacity(span);
                for x in x_lo..x_hi {
                    let cx = x as f64 + 0.5;
                    let px = m00 * cx + 0.0 + m02 - 0.5;
                    let bx = px.floor();
                    x_first.push((bx as isize - 1) as usize);
                    let w = catmull_rom_weights((px - bx) as f32);
                    wx0.push(w[0]);
                    wx1.push(w[1]);
                    wx2.push(w[2]);
                    wx3.push(w[3]);
                }

                output
                    .par_chunks_mut(width * BAND_ROWS)
                    .enumerate()
                    .for_each_init(
                        || {
                            (
                                [usize::MAX; 4],
                                [
                                    vec![0.0f32; span],
                                    vec![0.0f32; span],
                                    vec![0.0f32; span],
                                    vec![0.0f32; span],
                                ],
                            )
                        },
                        |(cached_sy, h_cache), (band_idx, band)| {
                            let y_base = band_idx.wrapping_mul(BAND_ROWS);
                            let data_ptr = data.as_ptr();
                            for (dy, row) in band.chunks_exact_mut(width).enumerate() {
                                let y = y_base.wrapping_add(dy);
                                let center_y = y as f64 + 0.5;
                                let position_y = 0.0 + m11 * center_y + m12 - 0.5;
                                if !position_y.is_finite() {
                                    continue;
                                }
                                let base_y = position_y.floor();
                                let first_y = base_y as isize - 1;
                                if first_y < top || first_y + 3 >= bottom {
                                    for (x, target) in row.iter_mut().enumerate() {
                                        let cx = x as f64 + 0.5;
                                        let px = m00 * cx + 0.0 + m02 - 0.5;
                                        if let Some(v) = eval_border_pixel(px, position_y) {
                                            *target = v;
                                        }
                                    }
                                    continue;
                                }
                                let fy = first_y as usize;
                                for k in 0..4usize {
                                    let sy = fy.wrapping_add(k);
                                    let slot = sy & 3;
                                    if cached_sy[slot] != sy {
                                        // SAFETY: `fy >= top >= 0`, `fy + 3 < bottom`, and
                                        // `data.len() >= max_needed`.
                                        let src_ptr =
                                            unsafe { data_ptr.add(sy.wrapping_mul(stride)) };
                                        compute_horiz_cubic_row(
                                            src_ptr,
                                            &x_first,
                                            &wx0,
                                            &wx1,
                                            &wx2,
                                            &wx3,
                                            &mut h_cache[slot],
                                        );
                                        cached_sy[slot] = sy;
                                    }
                                }
                                let h0 = &h_cache[fy & 3];
                                let h1 = &h_cache[fy.wrapping_add(1) & 3];
                                let h2 = &h_cache[fy.wrapping_add(2) & 3];
                                let h3 = &h_cache[fy.wrapping_add(3) & 3];
                                let wy = catmull_rom_weights((position_y - base_y) as f32);

                                for (x, target) in row[..x_lo].iter_mut().enumerate() {
                                    let cx = x as f64 + 0.5;
                                    let px = m00 * cx + 0.0 + m02 - 0.5;
                                    if let Some(v) = eval_border_pixel(px, position_y) {
                                        *target = v;
                                    }
                                }
                                combine_vertical_bilevel_row(
                                    h0,
                                    h1,
                                    h2,
                                    h3,
                                    wy,
                                    &mut row[x_lo..x_hi],
                                );
                                if is_continuous {
                                    // SAFETY: `fy + 2 < bottom`, `x_first[i] + 2 < right`.
                                    let r1_ptr = unsafe {
                                        data_ptr.add(fy.wrapping_add(1).wrapping_mul(stride))
                                    };
                                    let r2_ptr = unsafe {
                                        data_ptr.add(fy.wrapping_add(2).wrapping_mul(stride))
                                    };
                                    for (target, &fx) in row[x_lo..x_hi].iter_mut().zip(&x_first) {
                                        let (a, b, c, d) = unsafe {
                                            (
                                                *r1_ptr.add(fx.wrapping_add(1)),
                                                *r1_ptr.add(fx.wrapping_add(2)),
                                                *r2_ptr.add(fx.wrapping_add(1)),
                                                *r2_ptr.add(fx.wrapping_add(2)),
                                            )
                                        };
                                        *target = (*target)
                                            .clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d));
                                    }
                                }
                                for (offset, target) in row[x_hi..].iter_mut().enumerate() {
                                    let cx = x_hi.wrapping_add(offset) as f64 + 0.5;
                                    let px = m00 * cx + 0.0 + m02 - 0.5;
                                    if let Some(v) = eval_border_pixel(px, position_y) {
                                        *target = v;
                                    }
                                }
                            }
                        },
                    );
                return;
            }
        }

        // General affine path (deskewed / rotated / sheared pages): split each
        // row into `[0..x_lo)`, interior `[x_lo..x_hi)`, and `[x_hi..width)` and
        // evaluate 4 interior pixels at once in SIMD.
        output
            .par_chunks_mut(width * BAND_ROWS)
            .enumerate()
            .for_each(|(band_idx, band)| {
                let y_base = band_idx.wrapping_mul(BAND_ROWS);
                let s2 = stride.wrapping_mul(2);
                let s3 = stride.wrapping_mul(3);
                let data_ptr = data.as_ptr();
                for (dy, row) in band.chunks_exact_mut(width).enumerate() {
                    let y = y_base.wrapping_add(dy);
                    let center_y = y as f64 + 0.5;
                    let m01_cy = m01 * center_y;
                    let m11_cy = m11 * center_y;
                    let (x_lo, x_hi) = row_interior_x_range(
                        width, m00, m01_cy, m02, m10, m11_cy, m12, left, right, top, bottom,
                    );

                    for (x, target) in row[..x_lo].iter_mut().enumerate() {
                        let cx = x as f64 + 0.5;
                        let px = m00 * cx + m01_cy + m02 - 0.5;
                        let py = m10 * cx + m11_cy + m12 - 0.5;
                        if let Some(v) = eval_border_pixel(px, py) {
                            *target = v;
                        }
                    }

                    let interior = &mut row[x_lo..x_hi];
                    #[cfg(any(
                        all(target_arch = "aarch64", target_feature = "neon"),
                        target_arch = "x86_64"
                    ))]
                    let offset = {
                        let span = interior.len();
                        let mut offset = 0usize;
                        while offset + 4 <= span {
                            let mut r0 = [0u32; 4];
                            let mut r1 = [0u32; 4];
                            let mut r2 = [0u32; 4];
                            let mut r3 = [0u32; 4];
                            let mut tx = [0.0f32; 4];
                            let mut ty = [0.0f32; 4];
                            let mut uniform_diff = 0u32;
                            let mut uniform_bytes = [0u8; 4];
                            for k in 0..4usize {
                                let cx = x_lo.wrapping_add(offset).wrapping_add(k) as f64 + 0.5;
                                let px = m00 * cx + m01_cy + m02 - 0.5;
                                let py = m10 * cx + m11_cy + m12 - 0.5;
                                let bx = px.floor();
                                let by = py.floor();
                                tx[k] = (px - bx) as f32;
                                ty[k] = (py - by) as f32;
                                let origin = ((by as isize).wrapping_sub(1) as usize)
                                    .wrapping_mul(stride)
                                    .wrapping_add((bx as isize).wrapping_sub(1) as usize);
                                // SAFETY: `row_interior_x_range` verified `fx in left..=right-4`
                                // and `fy in top..=bottom-4`, and `data.len() >= max_needed`.
                                let (b0, b1, b2, b3) = unsafe {
                                    (
                                        *(data_ptr.add(origin) as *const [u8; 4]),
                                        *(data_ptr.add(origin.wrapping_add(stride))
                                            as *const [u8; 4]),
                                        *(data_ptr.add(origin.wrapping_add(s2)) as *const [u8; 4]),
                                        *(data_ptr.add(origin.wrapping_add(s3)) as *const [u8; 4]),
                                    )
                                };
                                let w0 = u32::from_ne_bytes(b0);
                                let w1 = u32::from_ne_bytes(b1);
                                let w2 = u32::from_ne_bytes(b2);
                                let w3 = u32::from_ne_bytes(b3);
                                r0[k] = w0;
                                r1[k] = w1;
                                r2[k] = w2;
                                r3[k] = w3;
                                let p0 = b0[0];
                                uniform_bytes[k] = p0;
                                let rep = u32::from_ne_bytes([p0, p0, p0, p0]);
                                uniform_diff |= (w0 ^ rep) | (w1 ^ rep) | (w2 ^ rep) | (w3 ^ rep);
                            }
                            let out4 = if uniform_diff == 0 {
                                uniform_bytes
                            } else {
                                #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                                // SAFETY: aarch64 NEON enabled.
                                unsafe {
                                    eval_cubic_gray_4x4_x4_neon(
                                        r0,
                                        r1,
                                        r2,
                                        r3,
                                        tx,
                                        ty,
                                        is_continuous,
                                    )
                                }
                                #[cfg(target_arch = "x86_64")]
                                // SAFETY: SSE2 guaranteed on x86_64.
                                unsafe {
                                    eval_cubic_gray_4x4_x4_sse2(
                                        r0,
                                        r1,
                                        r2,
                                        r3,
                                        tx,
                                        ty,
                                        is_continuous,
                                    )
                                }
                            };
                            // SAFETY: `offset + 4 <= span`.
                            unsafe {
                                *(interior.as_mut_ptr().add(offset) as *mut [u8; 4]) = out4;
                            }
                            offset = offset.wrapping_add(4);
                        }
                        offset
                    };
                    #[cfg(not(any(
                        all(target_arch = "aarch64", target_feature = "neon"),
                        target_arch = "x86_64"
                    )))]
                    let offset = 0usize;

                    if is_continuous {
                        for (rem_off, target) in interior[offset..].iter_mut().enumerate() {
                            let cx = x_lo.wrapping_add(offset).wrapping_add(rem_off) as f64 + 0.5;
                            let px = m00 * cx + m01_cy + m02 - 0.5;
                            let py = m10 * cx + m11_cy + m12 - 0.5;
                            let bx = px.floor();
                            let by = py.floor();
                            let origin = ((by as isize).wrapping_sub(1) as usize)
                                .wrapping_mul(stride)
                                .wrapping_add((bx as isize).wrapping_sub(1) as usize);
                            let (r1, r2) = unsafe {
                                (
                                    *(data_ptr.add(origin.wrapping_add(stride)) as *const [u8; 4]),
                                    *(data_ptr.add(origin.wrapping_add(s2)) as *const [u8; 4]),
                                )
                            };
                            let (a, b, c, d) = (r1[1], r1[2], r2[1], r2[2]);
                            if a == b && a == c && a == d {
                                *target = a;
                                continue;
                            }
                            let (r0, r3) = unsafe {
                                (
                                    *(data_ptr.add(origin) as *const [u8; 4]),
                                    *(data_ptr.add(origin.wrapping_add(s3)) as *const [u8; 4]),
                                )
                            };
                            let wx = catmull_rom_weights((px - bx) as f32);
                            let wy = catmull_rom_weights((py - by) as f32);
                            let rounded = eval_cubic_gray_4x4(r0, r1, r2, r3, wx, wy);
                            *target = rounded.clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d));
                        }
                    } else {
                        for (rem_off, target) in interior[offset..].iter_mut().enumerate() {
                            let cx = x_lo.wrapping_add(offset).wrapping_add(rem_off) as f64 + 0.5;
                            let px = m00 * cx + m01_cy + m02 - 0.5;
                            let py = m10 * cx + m11_cy + m12 - 0.5;
                            let bx = px.floor();
                            let by = py.floor();
                            let origin = ((by as isize).wrapping_sub(1) as usize)
                                .wrapping_mul(stride)
                                .wrapping_add((bx as isize).wrapping_sub(1) as usize);
                            let (r0, r1, r2, r3) = unsafe {
                                (
                                    *(data_ptr.add(origin) as *const [u8; 4]),
                                    *(data_ptr.add(origin.wrapping_add(stride)) as *const [u8; 4]),
                                    *(data_ptr.add(origin.wrapping_add(s2)) as *const [u8; 4]),
                                    *(data_ptr.add(origin.wrapping_add(s3)) as *const [u8; 4]),
                                )
                            };
                            let p0 = r0[0];
                            let rep = u32::from_ne_bytes([p0, p0, p0, p0]);
                            if ((u32::from_ne_bytes(r0) ^ rep)
                                | (u32::from_ne_bytes(r1) ^ rep)
                                | (u32::from_ne_bytes(r2) ^ rep)
                                | (u32::from_ne_bytes(r3) ^ rep))
                                == 0
                            {
                                *target = p0;
                                continue;
                            }
                            let wx = catmull_rom_weights((px - bx) as f32);
                            let wy = catmull_rom_weights((py - by) as f32);
                            *target = eval_cubic_gray_4x4(r0, r1, r2, r3, wx, wy);
                        }
                    }

                    for (offset, target) in row[x_hi..].iter_mut().enumerate() {
                        let cx = x_hi.wrapping_add(offset) as f64 + 0.5;
                        let px = m00 * cx + m01_cy + m02 - 0.5;
                        let py = m10 * cx + m11_cy + m12 - 0.5;
                        if let Some(v) = eval_border_pixel(px, py) {
                            *target = v;
                        }
                    }
                }
            });
    }

    fn render<const CHANNELS: usize>(
        &self,
        data: &[u8],
        source_width: usize,
        source_height: usize,
        stride: usize,
        output: &mut [u8],
    ) {
        let Self {
            inverse,
            leaf,
            width,
            sampling,
            ..
        } = *self;
        let pixels = data.as_chunks::<CHANNELS>().0;
        let source_width = source_width as isize;
        let source_height = source_height as isize;
        let left = (leaf.x.floor() as isize).clamp(0, source_width);
        let right = (leaf.right().ceil() as isize).clamp(left, source_width);
        let top = (leaf.y.floor() as isize).clamp(0, source_height);
        let bottom = (leaf.bottom().ceil() as isize).clamp(top, source_height);
        if width == 0 || left >= right || top >= bottom {
            return;
        }
        // Outside a continuous leaf is white. The enlarged threshold input
        // repeats its own edge at a split and reads paper beyond the raster.
        let tap = |index: isize, first: isize, end: isize, limit: isize| match sampling {
            CubicSampling::Continuous => (first..end).contains(&index).then_some(index as usize),
            CubicSampling::Bilevel { .. } => (0..limit)
                .contains(&index)
                .then(|| index.clamp(first, end - 1) as usize),
        };
        let matrix = inverse.matrix;
        let (m00, m01, m02) = (matrix[0][0], matrix[0][1], matrix[0][2]);
        let (m10, m11, m12) = (matrix[1][0], matrix[1][1], matrix[1][2]);
        let output = output.as_chunks_mut::<CHANNELS>().0;
        const BAND_ROWS: usize = 16;
        output
            .par_chunks_mut(width * BAND_ROWS)
            .enumerate()
            .for_each(|(band_idx, band)| {
                let y_base = band_idx * BAND_ROWS;
                for (dy, row) in band.chunks_exact_mut(width).enumerate() {
                    let y = y_base + dy;
                    let center_y = y as f64 + 0.5;
                    let m01_cy = m01 * center_y;
                    let m11_cy = m11 * center_y;
                    for (x, target) in row.iter_mut().enumerate() {
                        let center_x = x as f64 + 0.5;
                        let position_x = m00 * center_x + m01_cy + m02 - 0.5;
                        let position_y = m10 * center_x + m11_cy + m12 - 0.5;
                        if !position_x.is_finite() || !position_y.is_finite() {
                            continue;
                        }
                        let base_x = position_x.floor();
                        let base_y = position_y.floor();
                        let first_x = base_x as isize - 1;
                        let first_y = base_y as isize - 1;
                        let interior = first_x >= left
                            && first_x + 3 < right
                            && first_y >= top
                            && first_y + 3 < bottom;
                        let border: [[[u8; CHANNELS]; 4]; 4];
                        let taps: [&[[u8; CHANNELS]; 4]; 4] = if interior {
                            let origin = first_y as usize * stride + first_x as usize;
                            std::array::from_fn(|line| {
                                let start = origin + line * stride;
                                pixels[start..].first_chunk().unwrap()
                            })
                        } else {
                            border = std::array::from_fn(|line| {
                                let sy = tap(first_y + line as isize, top, bottom, source_height);
                                std::array::from_fn(|column| {
                                    let sx =
                                        tap(first_x + column as isize, left, right, source_width);
                                    match (sx, sy) {
                                        (Some(x), Some(y)) => pixels[y * stride + x],
                                        _ => [sampling.paper(); CHANNELS],
                                    }
                                })
                            });
                            border.each_ref()
                        };
                        if matches!(sampling, CubicSampling::Continuous)
                            && taps[1][1] == taps[1][2]
                            && taps[1][1] == taps[2][1]
                            && taps[1][1] == taps[2][2]
                        {
                            *target = taps[1][1];
                            continue;
                        }
                        let weights_x = catmull_rom_weights((position_x - base_x) as f32);
                        let weights_y = catmull_rom_weights((position_y - base_y) as f32);
                        for (channel, target) in target.iter_mut().enumerate() {
                            let mut value = 0.0f32;
                            for (row, weight_y) in taps.iter().zip(weights_y) {
                                let horizontal = weights_x[0] * f32::from(row[0][channel])
                                    + weights_x[1] * f32::from(row[1][channel])
                                    + weights_x[2] * f32::from(row[2][channel])
                                    + weights_x[3] * f32::from(row[3][channel]);
                                value += weight_y * horizontal;
                            }
                            let rounded = (value + 0.5) as u8;
                            *target = match sampling {
                                CubicSampling::Continuous => {
                                    let a = taps[1][1][channel];
                                    let b = taps[1][2][channel];
                                    let c = taps[2][1][channel];
                                    let d = taps[2][2][channel];
                                    rounded.clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d))
                                }
                                CubicSampling::Bilevel { .. } => rounded,
                            };
                        }
                    }
                }
            });
    }
}

pub(super) fn render_affine_gray_bicubic(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    leaf: Rect,
    outside_fill: u8,
) -> GrayImage {
    CubicSampler {
        width,
        height,
        inverse,
        leaf,
        sampling: CubicSampling::Bilevel {
            paper: outside_fill,
        },
    }
    .gray(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_reference_gray(sampler: &CubicSampler, source: &GrayImage) -> GrayImage {
        let mut output = GrayImage::new(sampler.width, sampler.height, sampler.sampling.paper());
        sampler.render::<1>(
            source.data(),
            source.width(),
            source.height(),
            source.stride(),
            output.data_mut(),
        );
        output
    }

    #[test]
    fn uniform_4x4_bilevel_skip_is_exact_for_all_bytes() {
        for v in 0u8..=255 {
            let row = [v; 4];
            for ti in 0..=16 {
                let tx = ti as f32 / 16.0;
                let wx = catmull_rom_weights(tx);
                for tj in 0..=16 {
                    let ty = tj as f32 / 16.0;
                    let wy = catmull_rom_weights(ty);
                    let mut value = 0.0f32;
                    for wy_k in wy {
                        let h = wx[0] * f32::from(v)
                            + wx[1] * f32::from(v)
                            + wx[2] * f32::from(v)
                            + wx[3] * f32::from(v);
                        value += wy_k * h;
                    }
                    assert_eq!((value + 0.5) as u8, v, "v={v} tx={tx} ty={ty}");
                    assert_eq!(eval_cubic_gray_4x4(row, row, row, row, wx, wy), v);
                }
            }
        }
    }

    #[test]
    fn cubic_gray_fast_paths_are_bit_identical_to_scalar_reference() {
        let (sw, sh) = (97usize, 83usize);
        let mut src = GrayImage::new(sw, sh, 240);
        for y in 0..sh {
            for x in 0..sw {
                let val = if (x / 7 + y / 5) % 3 == 0 {
                    240
                } else {
                    ((x * 37 + y * 53 + (x ^ y) * 11) & 0xFF) as u8
                };
                src.set(x, y, val);
            }
        }
        let leaf = Rect::new(5.0, 4.0, 86.0, 74.0);
        let cases = [
            // Axis-aligned 2x enlargement (600 DPI B&W case)
            Affine {
                matrix: [[0.5, 0.0, 4.25], [0.0, 0.5, 3.75], [0.0, 0.0, 1.0]],
            },
            // Mild deskew rotation + enlargement
            Affine {
                matrix: [
                    [0.4998, -0.0131, 6.2],
                    [0.0131, 0.4998, 2.8],
                    [0.0, 0.0, 1.0],
                ],
            },
            // Steeper negative rotation + slight scale
            Affine {
                matrix: [[0.92, 0.14, -2.5], [-0.14, 0.92, 9.1], [0.0, 0.0, 1.0]],
            },
            // Horizontal flip + scale
            Affine {
                matrix: [[-0.65, 0.0, 90.3], [0.0, 0.65, 1.1], [0.0, 0.0, 1.0]],
            },
        ];
        for sampling in [
            CubicSampling::Continuous,
            CubicSampling::Bilevel { paper: 245 },
        ] {
            for inverse in cases {
                for width in [137usize, 138, 139, 140, 141] {
                    let sampler = CubicSampler {
                        width,
                        height: 117,
                        inverse,
                        leaf,
                        sampling,
                    };
                    let got = sampler.gray(&src);
                    let expected = scalar_reference_gray(&sampler, &src);
                    assert_eq!(
                        got.data(),
                        expected.data(),
                        "mismatch for width={width} {:?}",
                        inverse.matrix
                    );
                }
            }
        }

        // At either sign the first and last rows have no whole interior pixel.
        let (width, height) = (578, 800);
        let mut src = GrayImage::new(width, height, 0);
        for (i, pixel) in src.data_mut().iter_mut().enumerate() {
            *pixel = i as u8;
        }
        for angle_degrees in [0.2, -0.2] {
            let deskew = DeskewResult {
                angle_degrees,
                confidence: 1.0,
                accepted: true,
            };
            let sampler = CubicSampler {
                width,
                height,
                inverse: deskew_transform(width, height, deskew).inverse().unwrap(),
                leaf: Rect::new(0.0, 0.0, width as f64, height as f64),
                sampling: CubicSampling::Continuous,
            };
            assert_eq!(
                sampler.gray(&src).data(),
                scalar_reference_gray(&sampler, &src).data(),
                "deskew {angle_degrees}°"
            );
        }
    }
}
