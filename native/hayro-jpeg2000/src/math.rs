#[cfg(test)]
use alloc::vec;
use alloc::vec::Vec;

pub(crate) const SIMD_WIDTH: usize = 8;

#[cfg(feature = "simd")]
mod inner {
    use super::SIMD_WIDTH;
    use core::ops::{Add, AddAssign, DivAssign, Mul, MulAssign, Sub, SubAssign};
    use fearless_simd::{SimdBase, SimdFloat};

    pub(crate) use fearless_simd::{Level, Simd, dispatch};

    #[derive(Copy, Clone)]
    #[allow(non_camel_case_types)]
    #[repr(C, align(32))]
    pub(crate) struct f32x8<S: Simd> {
        inner: fearless_simd::f32x8<S>,
    }

    impl<S: Simd> f32x8<S> {
        #[inline(always)]
        pub(crate) fn from_slice(simd: S, slice: &[f32]) -> Self {
            Self {
                inner: fearless_simd::f32x8::from_slice(simd, slice),
            }
        }

        #[inline(always)]
        pub(crate) fn splat(simd: S, value: f32) -> Self {
            Self {
                inner: fearless_simd::f32x8::splat(simd, value),
            }
        }

        #[inline(always)]
        pub(crate) fn mul_add(self, mul: Self, addend: Self) -> Self {
            Self {
                inner: self.inner.mul_add(mul.inner, addend.inner),
            }
        }

        #[inline(always)]
        pub(crate) fn mul_add_exact(self, mul: Self, addend: Self) -> Self {
            Self {
                inner: self.inner.mul_add_precise(mul.inner, addend.inner),
            }
        }

        #[inline(always)]
        pub(crate) fn floor(self) -> Self {
            Self {
                inner: self.inner.floor(),
            }
        }

        #[inline(always)]
        pub(crate) fn store(self, slice: &mut [f32]) {
            self.inner.store_slice(&mut slice[..SIMD_WIDTH]);
        }

        #[inline(always)]
        pub(crate) fn zip_low(self, other: Self) -> Self {
            Self {
                inner: self.inner.zip_low(other.inner),
            }
        }

        #[inline(always)]
        pub(crate) fn zip_high(self, other: Self) -> Self {
            Self {
                inner: self.inner.zip_high(other.inner),
            }
        }

        #[inline(always)]
        pub(crate) fn min(self, other: Self) -> Self {
            Self {
                inner: self.inner.min(other.inner),
            }
        }

        #[inline(always)]
        pub(crate) fn max(self, other: Self) -> Self {
            Self {
                inner: self.inner.max(other.inner),
            }
        }
    }

    impl<S: Simd> Add for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn add(self, rhs: Self) -> Self {
            Self {
                inner: self.inner + rhs.inner,
            }
        }
    }

    impl<S: Simd> Sub for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn sub(self, rhs: Self) -> Self {
            Self {
                inner: self.inner - rhs.inner,
            }
        }
    }

    impl<S: Simd> Mul for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn mul(self, rhs: Self) -> Self {
            Self {
                inner: self.inner * rhs.inner,
            }
        }
    }

    impl<S: Simd> Add<f32> for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn add(self, rhs: f32) -> Self {
            Self {
                inner: self.inner + rhs,
            }
        }
    }

    impl<S: Simd> Mul<f32> for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn mul(self, rhs: f32) -> Self {
            Self {
                inner: self.inner * rhs,
            }
        }
    }

    impl<S: Simd> AddAssign for f32x8<S> {
        #[inline(always)]
        fn add_assign(&mut self, rhs: Self) {
            self.inner = self.inner + rhs.inner;
        }
    }

    impl<S: Simd> SubAssign for f32x8<S> {
        #[inline(always)]
        fn sub_assign(&mut self, rhs: Self) {
            self.inner = self.inner - rhs.inner;
        }
    }

    impl<S: Simd> MulAssign<f32> for f32x8<S> {
        #[inline(always)]
        fn mul_assign(&mut self, rhs: f32) {
            self.inner = self.inner * rhs;
        }
    }

    impl<S: Simd> DivAssign<f32> for f32x8<S> {
        #[inline(always)]
        fn div_assign(&mut self, rhs: f32) {
            self.inner = self.inner / rhs;
        }
    }

    #[inline(always)]
    pub(crate) fn round_and_interleave<S: Simd, const N: usize>(
        simd: S,
        channels: [&[f32; 16]; N],
        scale: f32,
        out: &mut [u8],
    ) {
        match N {
            1 => to_u8(simd, channels[0], scale).store_slice(out),
            2 => {
                let (low, high) = simd.interleave_u8x16(
                    to_u8(simd, channels[0], scale),
                    to_u8(simd, channels[1], scale),
                );
                let (out_low, out_high) = out.split_at_mut(16);
                low.store_slice(out_low);
                high.store_slice(out_high);
            }
            3 => {
                let (c0, c1, c2) = (
                    to_u8(simd, channels[0], scale),
                    to_u8(simd, channels[1], scale),
                    to_u8(simd, channels[2], scale),
                );
                for (out, [i0, i1, i2]) in out.as_chunks_mut::<16>().0.iter_mut().zip(THREE_WAY) {
                    let interleaved = c0.swizzle_dyn_precise(i0)
                        | c1.swizzle_dyn_precise(i1)
                        | c2.swizzle_dyn_precise(i2);
                    interleaved.store_slice(out);
                }
            }
            4 => {
                let channels = [
                    to_u8(simd, channels[0], scale),
                    to_u8(simd, channels[1], scale),
                    to_u8(simd, channels[2], scale),
                    to_u8(simd, channels[3], scale),
                ];
                simd.store_four_interleaved_u8x16(channels, out.try_into().unwrap());
            }
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    fn to_u8<S: Simd>(simd: S, values: &[f32; 16], scale: f32) -> fearless_simd::u8x16<S> {
        let scale = fearless_simd::f32x8::splat(simd, scale);
        let half = fearless_simd::f32x8::splat(simd, 0.5);
        let convert = |i: usize| {
            let v = fearless_simd::f32x8::from_slice(simd, &values[i..i + 8]) * scale + half;

            #[cfg(target_arch = "aarch64")]
            {
                let (a, b) = simd.split_u32x8(simd.cvt_u32_precise_f32x8(v));
                simd.saturating_narrow_u32x4(a, b)
            }

            #[cfg(not(target_arch = "aarch64"))]
            {
                use fearless_simd::Bytes;

                let zero = fearless_simd::f32x8::splat(simd, 0.0);
                let max = fearless_simd::f32x8::splat(simd, 255.0);
                let (a, b) = simd
                    .split_i32x8(simd.cvt_i32_f32x8(simd.min_f32x8(simd.max_f32x8(v, zero), max)));
                simd.relaxed_narrow_i32x4(a, b).bitcast()
            }
        };
        simd.saturating_narrow_u16x8(convert(0), convert(8))
    }

    const THREE_WAY: [[[u8; 16]; 3]; 3] = three_way_indices();

    const fn three_way_indices() -> [[[u8; 16]; 3]; 3] {
        let mut indices = [[[0x80; 16]; 3]; 3];
        let mut i = 0;
        while i < 48 {
            indices[i / 16][i % 3][i % 16] = (i / 3) as u8;
            i += 1;
        }
        indices
    }

    #[inline(always)]
    fn poppler_f32x8_to_u16x8<S: Simd, const IRREV: bool>(
        simd: S,
        v: fearless_simd::f32x8<S>,
        dc: fearless_simd::f32x8<S>,
        zero: fearless_simd::f32x8<S>,
        max: fearless_simd::f32x8<S>,
    ) -> fearless_simd::u16x8<S> {
        use fearless_simd::Bytes;

        let rounded = if IRREV {
            simd.round_ties_even_f32x8(v)
        } else {
            simd.trunc_f32x8(v)
        };
        let clamped = simd.min_f32x8(simd.max_f32x8(rounded + dc, zero), max);
        let (a, b) = simd.split_i32x8(simd.cvt_i32_f32x8(clamped));
        simd.saturating_narrow_i32x4(a, b).bitcast()
    }

    #[inline(always)]
    fn poppler_f32x16_to_u8x16<S: Simd, const IRREV: bool>(
        simd: S,
        lo: fearless_simd::f32x8<S>,
        hi: fearless_simd::f32x8<S>,
        dc: fearless_simd::f32x8<S>,
        zero: fearless_simd::f32x8<S>,
        max: fearless_simd::f32x8<S>,
    ) -> fearless_simd::u8x16<S> {
        let u_lo = poppler_f32x8_to_u16x8::<S, IRREV>(simd, lo, dc, zero, max);
        let u_hi = poppler_f32x8_to_u16x8::<S, IRREV>(simd, hi, dc, zero, max);
        simd.saturating_narrow_u16x8(u_lo, u_hi)
    }

    #[inline(always)]
    fn interleave_rgb16<S: Simd>(
        c0: fearless_simd::u8x16<S>,
        c1: fearless_simd::u8x16<S>,
        c2: fearless_simd::u8x16<S>,
        masks: &[[fearless_simd::u8x16<S>; 3]; 3],
        dst: &mut [u8; 48],
    ) {
        let (p0, rest) = dst.split_at_mut(16);
        let (p1, p2) = rest.split_at_mut(16);
        (c0.swizzle_dyn_precise(masks[0][0])
            | c1.swizzle_dyn_precise(masks[0][1])
            | c2.swizzle_dyn_precise(masks[0][2]))
        .store_slice(p0);
        (c0.swizzle_dyn_precise(masks[1][0])
            | c1.swizzle_dyn_precise(masks[1][1])
            | c2.swizzle_dyn_precise(masks[1][2]))
        .store_slice(p1);
        (c0.swizzle_dyn_precise(masks[2][0])
            | c1.swizzle_dyn_precise(masks[2][1])
            | c2.swizzle_dyn_precise(masks[2][2]))
        .store_slice(p2);
    }

    #[inline(always)]
    fn three_way_masks<S: Simd>(simd: S) -> [[fearless_simd::u8x16<S>; 3]; 3] {
        [
            [
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[0][0]),
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[0][1]),
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[0][2]),
            ],
            [
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[1][0]),
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[1][1]),
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[1][2]),
            ],
            [
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[2][0]),
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[2][1]),
                fearless_simd::u8x16::from_slice(simd, &THREE_WAY[2][2]),
            ],
        ]
    }

    pub(crate) fn pack_poppler_8bit_gray_simd<const IRREV: bool>(
        src: &[f32],
        out: &mut [u8],
    ) -> usize {
        dispatch!(Level::new(), simd => {
            let dc = fearless_simd::f32x8::splat(simd, 128.0);
            let zero = fearless_simd::f32x8::splat(simd, 0.0);
            let max = fearless_simd::f32x8::splat(simd, 255.0);
            let (src_chunks, _) = src.as_chunks::<16>();
            let (out_chunks, _) = out.as_chunks_mut::<16>();
            let count = src_chunks.len().min(out_chunks.len());
            for (s, o) in src_chunks[..count]
                .iter()
                .zip(out_chunks[..count].iter_mut())
            {
                let lo = fearless_simd::f32x8::from_slice(simd, &s[..8]);
                let hi = fearless_simd::f32x8::from_slice(simd, &s[8..]);
                poppler_f32x16_to_u8x16::<_, IRREV>(simd, lo, hi, dc, zero, max).store_slice(o);
            }
            count * 16
        })
    }

    pub(crate) fn pack_poppler_8bit_rgb_simd<const IRREV: bool>(
        s0: &[f32],
        s1: &[f32],
        s2: &[f32],
        out: &mut [u8],
    ) -> usize {
        dispatch!(Level::new(), simd => {
            let dc = fearless_simd::f32x8::splat(simd, 128.0);
            let zero = fearless_simd::f32x8::splat(simd, 0.0);
            let max = fearless_simd::f32x8::splat(simd, 255.0);
            let masks = three_way_masks(simd);
            let (c0_chunks, _) = s0.as_chunks::<16>();
            let (c1_chunks, _) = s1.as_chunks::<16>();
            let (c2_chunks, _) = s2.as_chunks::<16>();
            let (out_chunks, _) = out.as_chunks_mut::<48>();
            let count = c0_chunks
                .len()
                .min(c1_chunks.len())
                .min(c2_chunks.len())
                .min(out_chunks.len());
            for (((a, b), c), dst) in c0_chunks[..count]
                .iter()
                .zip(&c1_chunks[..count])
                .zip(&c2_chunks[..count])
                .zip(&mut out_chunks[..count])
            {
                let v0 = poppler_f32x16_to_u8x16::<_, IRREV>(
                    simd,
                    fearless_simd::f32x8::from_slice(simd, &a[..8]),
                    fearless_simd::f32x8::from_slice(simd, &a[8..]),
                    dc,
                    zero,
                    max,
                );
                let v1 = poppler_f32x16_to_u8x16::<_, IRREV>(
                    simd,
                    fearless_simd::f32x8::from_slice(simd, &b[..8]),
                    fearless_simd::f32x8::from_slice(simd, &b[8..]),
                    dc,
                    zero,
                    max,
                );
                let v2 = poppler_f32x16_to_u8x16::<_, IRREV>(
                    simd,
                    fearless_simd::f32x8::from_slice(simd, &c[..8]),
                    fearless_simd::f32x8::from_slice(simd, &c[8..]),
                    dc,
                    zero,
                    max,
                );
                interleave_rgb16(v0, v1, v2, &masks, dst);
            }
            count * 16
        })
    }

    pub(crate) fn pack_poppler_8bit_rgb_mct_simd<const IRREV: bool>(
        s0: &[f32],
        s1: &[f32],
        s2: &[f32],
        out: &mut [u8],
    ) {
        dispatch!(Level::new(), simd => {
            let dc = fearless_simd::f32x8::splat(simd, 128.0);
            let zero = fearless_simd::f32x8::splat(simd, 0.0);
            let max = fearless_simd::f32x8::splat(simd, 255.0);
            let masks = three_way_masks(simd);
            let c_cr_r = fearless_simd::f32x8::splat(simd, 1.402);
            let c_cr_g = fearless_simd::f32x8::splat(simd, -0.71414);
            let c_cb_g = fearless_simd::f32x8::splat(simd, -0.34413);
            let c_cb_b = fearless_simd::f32x8::splat(simd, 1.772);
            let c_quarter = fearless_simd::f32x8::splat(simd, 0.25);

            #[inline(always)]
            fn mct_8<S: Simd, const IRREV: bool>(
                y0: fearless_simd::f32x8<S>,
                y1: fearless_simd::f32x8<S>,
                y2: fearless_simd::f32x8<S>,
                c_cr_r: fearless_simd::f32x8<S>,
                c_cr_g: fearless_simd::f32x8<S>,
                c_cb_g: fearless_simd::f32x8<S>,
                c_cb_b: fearless_simd::f32x8<S>,
                c_quarter: fearless_simd::f32x8<S>,
            ) -> (
                fearless_simd::f32x8<S>,
                fearless_simd::f32x8<S>,
                fearless_simd::f32x8<S>,
            ) {
                if IRREV {
                    let i0 = y2.mul_add(c_cr_r, y0);
                    let i1 = y2.mul_add(c_cr_g, y1.mul_add(c_cb_g, y0));
                    let i2 = y1.mul_add(c_cb_b, y0);
                    (i0, i1, i2)
                } else {
                    let i1 = y0 - ((y2 + y1) * c_quarter).floor();
                    let i0 = y2 + i1;
                    let i2 = y1 + i1;
                    (i0, i1, i2)
                }
            }

            let process_16 = |a: &[f32; 16], b: &[f32; 16], c: &[f32; 16], dst: &mut [u8; 48]| {
                let (r_lo, g_lo, b_lo) = mct_8::<_, IRREV>(
                    fearless_simd::f32x8::from_slice(simd, &a[..8]),
                    fearless_simd::f32x8::from_slice(simd, &b[..8]),
                    fearless_simd::f32x8::from_slice(simd, &c[..8]),
                    c_cr_r,
                    c_cr_g,
                    c_cb_g,
                    c_cb_b,
                    c_quarter,
                );
                let (r_hi, g_hi, b_hi) = mct_8::<_, IRREV>(
                    fearless_simd::f32x8::from_slice(simd, &a[8..]),
                    fearless_simd::f32x8::from_slice(simd, &b[8..]),
                    fearless_simd::f32x8::from_slice(simd, &c[8..]),
                    c_cr_r,
                    c_cr_g,
                    c_cb_g,
                    c_cb_b,
                    c_quarter,
                );
                let v0 = poppler_f32x16_to_u8x16::<_, IRREV>(simd, r_lo, r_hi, dc, zero, max);
                let v1 = poppler_f32x16_to_u8x16::<_, IRREV>(simd, g_lo, g_hi, dc, zero, max);
                let v2 = poppler_f32x16_to_u8x16::<_, IRREV>(simd, b_lo, b_hi, dc, zero, max);
                interleave_rgb16(v0, v1, v2, &masks, dst);
            };

            let n = s0.len().min(s1.len()).min(s2.len()).min(out.len() / 3);
            let blocks = (n / 16) * 16;
            let (c0_chunks, _) = s0[..blocks].as_chunks::<16>();
            let (c1_chunks, _) = s1[..blocks].as_chunks::<16>();
            let (c2_chunks, _) = s2[..blocks].as_chunks::<16>();
            let (out_chunks, _) = out[..blocks * 3].as_chunks_mut::<48>();

            for (((a, b), c), dst) in c0_chunks
                .iter()
                .zip(c1_chunks)
                .zip(c2_chunks)
                .zip(out_chunks.iter_mut())
            {
                process_16(a, b, c, dst);
            }

            let rem = n - blocks;
            if rem > 0 {
                let mut t0 = [0.0_f32; 16];
                let mut t1 = [0.0_f32; 16];
                let mut t2 = [0.0_f32; 16];
                t0[..rem].copy_from_slice(&s0[blocks..n]);
                t1[..rem].copy_from_slice(&s1[blocks..n]);
                t2[..rem].copy_from_slice(&s2[blocks..n]);
                let mut tmp = [0_u8; 48];
                process_16(&t0, &t1, &t2, &mut tmp);
                out[blocks * 3..n * 3].copy_from_slice(&tmp[..rem * 3]);
            }
        });
    }

    #[inline(always)]
    pub(crate) fn dequantize_stripe_rows<S: Simd, const SHIFT_RIGHT_1: bool, const SCALE: bool>(
        simd: S,
        stripe_slice: &[u32],
        r0: &mut [f32],
        r1: &mut [f32],
        r2: &mut [f32],
        r3: &mut [f32],
        step: f32,
    ) {
        use fearless_simd::Bytes;

        let mask_mag = fearless_simd::i32x4::splat(simd, 0x7FFF_FFFF);
        let step_v = fearless_simd::f32x4::splat(simd, step);

        #[inline(always)]
        fn convert4<S: Simd, const SHIFT_RIGHT_1: bool, const SCALE: bool>(
            simd: S,
            raw: fearless_simd::u32x4<S>,
            mask_mag: fearless_simd::i32x4<S>,
            step_v: fearless_simd::f32x4<S>,
        ) -> fearless_simd::f32x4<S> {
            let ci: fearless_simd::i32x4<S> = raw.bitcast();
            let sign_mask = ci >> 31;
            let mag = if SHIFT_RIGHT_1 {
                (ci & mask_mag) >> 1
            } else {
                ci & mask_mag
            };
            let signed = (mag ^ sign_mask) - sign_mask;
            let f = simd.cvt_f32_i32x4(signed);
            if SCALE { f * step_v } else { f }
        }

        let (chunks16, tail_u32) = stripe_slice.as_chunks::<16>();
        let (r0_chunks, r0_tail) = r0.as_chunks_mut::<4>();
        let (r1_chunks, r1_tail) = r1.as_chunks_mut::<4>();
        let (r2_chunks, r2_tail) = r2.as_chunks_mut::<4>();
        let (r3_chunks, r3_tail) = r3.as_chunks_mut::<4>();

        for ((((src, d0), d1), d2), d3) in chunks16
            .iter()
            .zip(r0_chunks)
            .zip(r1_chunks)
            .zip(r2_chunks)
            .zip(r3_chunks)
        {
            let [u0, u1, u2, u3] = simd.load_four_interleaved_u32x4(src);
            convert4::<S, SHIFT_RIGHT_1, SCALE>(simd, u0, mask_mag, step_v).store_slice(d0);
            convert4::<S, SHIFT_RIGHT_1, SCALE>(simd, u1, mask_mag, step_v).store_slice(d1);
            convert4::<S, SHIFT_RIGHT_1, SCALE>(simd, u2, mask_mag, step_v).store_slice(d2);
            convert4::<S, SHIFT_RIGHT_1, SCALE>(simd, u3, mask_mag, step_v).store_slice(d3);
        }

        for ((((c, d0), d1), d2), d3) in tail_u32
            .as_chunks::<4>()
            .0
            .iter()
            .zip(r0_tail)
            .zip(r1_tail)
            .zip(r2_tail)
            .zip(r3_tail)
        {
            *d0 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[0], step);
            *d1 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[1], step);
            *d2 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[2], step);
            *d3 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[3], step);
        }
    }
}

#[cfg(all(
    not(feature = "simd"),
    target_arch = "wasm32",
    target_feature = "simd128"
))]
mod inner {
    use core::arch::wasm32::{
        f32x4, f32x4_add, f32x4_convert_i32x4, f32x4_demote_f64x2_zero, f32x4_div,
        f32x4_extract_lane, f32x4_floor, f32x4_max, f32x4_min, f32x4_mul, f32x4_nearest,
        f32x4_splat, f32x4_sub, f32x4_trunc, f64x2_add, f64x2_mul, f64x2_promote_low_f32x4,
        i8x16_swizzle, i16x8_narrow_i32x4, i32x4, i32x4_shr, i32x4_shuffle, i32x4_splat, i32x4_sub,
        i32x4_trunc_sat_f32x4, u8x16, u8x16_extract_lane, u8x16_narrow_i16x8, u32x4_shuffle, v128,
        v128_and, v128_or, v128_xor,
    };
    use core::marker::PhantomData;
    use core::ops::{Add, AddAssign, DivAssign, Mul, MulAssign, Sub, SubAssign};

    pub(crate) trait Simd: Copy + Clone {}

    #[derive(Copy, Clone)]
    pub(crate) struct WasmSimd;
    impl Simd for WasmSimd {}

    pub(crate) struct Level;
    impl Level {
        #[inline(always)]
        pub(crate) fn new() -> Self {
            Self
        }
    }

    #[derive(Copy, Clone)]
    #[allow(non_camel_case_types)]
    pub(crate) struct f32x8<S: Simd> {
        lo: v128,
        hi: v128,
        _marker: PhantomData<S>,
    }

    #[inline(always)]
    fn fma_f32x4_via_f64x2(a: v128, b: v128, c: v128) -> v128 {
        let lo = f32x4_demote_f64x2_zero(f64x2_add(
            f64x2_mul(f64x2_promote_low_f32x4(a), f64x2_promote_low_f32x4(b)),
            f64x2_promote_low_f32x4(c),
        ));
        let a_hi = i32x4_shuffle::<2, 3, 2, 3>(a, a);
        let b_hi = i32x4_shuffle::<2, 3, 2, 3>(b, b);
        let c_hi = i32x4_shuffle::<2, 3, 2, 3>(c, c);
        let hi = f32x4_demote_f64x2_zero(f64x2_add(
            f64x2_mul(f64x2_promote_low_f32x4(a_hi), f64x2_promote_low_f32x4(b_hi)),
            f64x2_promote_low_f32x4(c_hi),
        ));
        i32x4_shuffle::<0, 1, 4, 5>(lo, hi)
    }

    #[inline(always)]
    fn load4(s: &[f32]) -> v128 {
        f32x4(s[0], s[1], s[2], s[3])
    }

    #[inline(always)]
    fn store4(v: v128, s: &mut [f32]) {
        s[0] = f32x4_extract_lane::<0>(v);
        s[1] = f32x4_extract_lane::<1>(v);
        s[2] = f32x4_extract_lane::<2>(v);
        s[3] = f32x4_extract_lane::<3>(v);
    }

    #[inline(always)]
    fn store16_u8(v: v128, dst: &mut [u8; 16]) {
        dst[0] = u8x16_extract_lane::<0>(v);
        dst[1] = u8x16_extract_lane::<1>(v);
        dst[2] = u8x16_extract_lane::<2>(v);
        dst[3] = u8x16_extract_lane::<3>(v);
        dst[4] = u8x16_extract_lane::<4>(v);
        dst[5] = u8x16_extract_lane::<5>(v);
        dst[6] = u8x16_extract_lane::<6>(v);
        dst[7] = u8x16_extract_lane::<7>(v);
        dst[8] = u8x16_extract_lane::<8>(v);
        dst[9] = u8x16_extract_lane::<9>(v);
        dst[10] = u8x16_extract_lane::<10>(v);
        dst[11] = u8x16_extract_lane::<11>(v);
        dst[12] = u8x16_extract_lane::<12>(v);
        dst[13] = u8x16_extract_lane::<13>(v);
        dst[14] = u8x16_extract_lane::<14>(v);
        dst[15] = u8x16_extract_lane::<15>(v);
    }

    #[inline(always)]
    fn load16_u8_mask(m: [u8; 16]) -> v128 {
        u8x16(
            m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9], m[10], m[11], m[12], m[13],
            m[14], m[15],
        )
    }

    impl<S: Simd> f32x8<S> {
        #[inline(always)]
        pub(crate) fn from_slice(_simd: S, slice: &[f32]) -> Self {
            Self {
                lo: load4(&slice[0..4]),
                hi: load4(&slice[4..8]),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn splat(_simd: S, value: f32) -> Self {
            let v = f32x4_splat(value);
            Self {
                lo: v,
                hi: v,
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn mul_add(self, mul: Self, addend: Self) -> Self {
            Self {
                lo: f32x4_add(f32x4_mul(self.lo, mul.lo), addend.lo),
                hi: f32x4_add(f32x4_mul(self.hi, mul.hi), addend.hi),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn mul_add_exact(self, mul: Self, addend: Self) -> Self {
            Self {
                lo: fma_f32x4_via_f64x2(self.lo, mul.lo, addend.lo),
                hi: fma_f32x4_via_f64x2(self.hi, mul.hi, addend.hi),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn floor(self) -> Self {
            Self {
                lo: f32x4_floor(self.lo),
                hi: f32x4_floor(self.hi),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn store(self, slice: &mut [f32]) {
            store4(self.lo, &mut slice[0..4]);
            store4(self.hi, &mut slice[4..8]);
        }

        #[inline(always)]
        pub(crate) fn zip_low(self, other: Self) -> Self {
            Self {
                lo: i32x4_shuffle::<0, 4, 1, 5>(self.lo, other.lo),
                hi: i32x4_shuffle::<2, 6, 3, 7>(self.lo, other.lo),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn zip_high(self, other: Self) -> Self {
            Self {
                lo: i32x4_shuffle::<0, 4, 1, 5>(self.hi, other.hi),
                hi: i32x4_shuffle::<2, 6, 3, 7>(self.hi, other.hi),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn min(self, other: Self) -> Self {
            Self {
                lo: f32x4_min(self.lo, other.lo),
                hi: f32x4_min(self.hi, other.hi),
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn max(self, other: Self) -> Self {
            Self {
                lo: f32x4_max(self.lo, other.lo),
                hi: f32x4_max(self.hi, other.hi),
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Add for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn add(self, rhs: Self) -> Self {
            Self {
                lo: f32x4_add(self.lo, rhs.lo),
                hi: f32x4_add(self.hi, rhs.hi),
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Sub for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn sub(self, rhs: Self) -> Self {
            Self {
                lo: f32x4_sub(self.lo, rhs.lo),
                hi: f32x4_sub(self.hi, rhs.hi),
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Mul for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn mul(self, rhs: Self) -> Self {
            Self {
                lo: f32x4_mul(self.lo, rhs.lo),
                hi: f32x4_mul(self.hi, rhs.hi),
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Add<f32> for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn add(self, rhs: f32) -> Self {
            let r = f32x4_splat(rhs);
            Self {
                lo: f32x4_add(self.lo, r),
                hi: f32x4_add(self.hi, r),
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Mul<f32> for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn mul(self, rhs: f32) -> Self {
            let r = f32x4_splat(rhs);
            Self {
                lo: f32x4_mul(self.lo, r),
                hi: f32x4_mul(self.hi, r),
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> AddAssign for f32x8<S> {
        #[inline(always)]
        fn add_assign(&mut self, rhs: Self) {
            self.lo = f32x4_add(self.lo, rhs.lo);
            self.hi = f32x4_add(self.hi, rhs.hi);
        }
    }

    impl<S: Simd> SubAssign for f32x8<S> {
        #[inline(always)]
        fn sub_assign(&mut self, rhs: Self) {
            self.lo = f32x4_sub(self.lo, rhs.lo);
            self.hi = f32x4_sub(self.hi, rhs.hi);
        }
    }

    impl<S: Simd> MulAssign<f32> for f32x8<S> {
        #[inline(always)]
        fn mul_assign(&mut self, rhs: f32) {
            let r = f32x4_splat(rhs);
            self.lo = f32x4_mul(self.lo, r);
            self.hi = f32x4_mul(self.hi, r);
        }
    }

    impl<S: Simd> DivAssign<f32> for f32x8<S> {
        #[inline(always)]
        fn div_assign(&mut self, rhs: f32) {
            let r = f32x4_splat(rhs);
            self.lo = f32x4_div(self.lo, r);
            self.hi = f32x4_div(self.hi, r);
        }
    }

    #[inline(always)]
    fn poppler_u8x16_8bit<const IRREV: bool>(a: v128, b: v128, c: v128, d: v128, dc: v128) -> v128 {
        let round = |v: v128| {
            if IRREV {
                f32x4_nearest(v)
            } else {
                f32x4_trunc(v)
            }
        };
        let a = i32x4_trunc_sat_f32x4(f32x4_add(round(a), dc));
        let b = i32x4_trunc_sat_f32x4(f32x4_add(round(b), dc));
        let c = i32x4_trunc_sat_f32x4(f32x4_add(round(c), dc));
        let d = i32x4_trunc_sat_f32x4(f32x4_add(round(d), dc));
        let ab = i16x8_narrow_i32x4(a, b);
        let cd = i16x8_narrow_i32x4(c, d);
        u8x16_narrow_i16x8(ab, cd)
    }

    const THREE_WAY: [[[u8; 16]; 3]; 3] = three_way_indices();

    const fn three_way_indices() -> [[[u8; 16]; 3]; 3] {
        let mut indices = [[[0x80; 16]; 3]; 3];
        let mut i = 0;
        while i < 48 {
            indices[i / 16][i % 3][i % 16] = (i / 3) as u8;
            i += 1;
        }
        indices
    }

    #[inline(always)]
    pub(crate) fn pack_poppler_8bit_gray_simd<const IRREV: bool>(
        src: &[f32],
        out: &mut [u8],
    ) -> usize {
        let dc = f32x4_splat(128.0);
        let (src_chunks, _) = src.as_chunks::<16>();
        let (out_chunks, _) = out.as_chunks_mut::<16>();
        let count = src_chunks.len().min(out_chunks.len());
        for (s, o) in src_chunks[..count]
            .iter()
            .zip(out_chunks[..count].iter_mut())
        {
            store16_u8(
                poppler_u8x16_8bit::<IRREV>(
                    load4(&s[0..4]),
                    load4(&s[4..8]),
                    load4(&s[8..12]),
                    load4(&s[12..16]),
                    dc,
                ),
                o,
            );
        }
        count * 16
    }

    #[inline(always)]
    pub(crate) fn pack_poppler_8bit_rgb_simd<const IRREV: bool>(
        s0: &[f32],
        s1: &[f32],
        s2: &[f32],
        out: &mut [u8],
    ) -> usize {
        let dc = f32x4_splat(128.0);
        let m00 = load16_u8_mask(THREE_WAY[0][0]);
        let m01 = load16_u8_mask(THREE_WAY[0][1]);
        let m02 = load16_u8_mask(THREE_WAY[0][2]);
        let m10 = load16_u8_mask(THREE_WAY[1][0]);
        let m11 = load16_u8_mask(THREE_WAY[1][1]);
        let m12 = load16_u8_mask(THREE_WAY[1][2]);
        let m20 = load16_u8_mask(THREE_WAY[2][0]);
        let m21 = load16_u8_mask(THREE_WAY[2][1]);
        let m22 = load16_u8_mask(THREE_WAY[2][2]);

        let (c0_chunks, _) = s0.as_chunks::<16>();
        let (c1_chunks, _) = s1.as_chunks::<16>();
        let (c2_chunks, _) = s2.as_chunks::<16>();
        let (out_chunks, _) = out.as_chunks_mut::<48>();
        let count = c0_chunks
            .len()
            .min(c1_chunks.len())
            .min(c2_chunks.len())
            .min(out_chunks.len());

        for (((a, b), c), dst) in c0_chunks[..count]
            .iter()
            .zip(&c1_chunks[..count])
            .zip(&c2_chunks[..count])
            .zip(out_chunks[..count].iter_mut())
        {
            let v0 = poppler_u8x16_8bit::<IRREV>(
                load4(&a[0..4]),
                load4(&a[4..8]),
                load4(&a[8..12]),
                load4(&a[12..16]),
                dc,
            );
            let v1 = poppler_u8x16_8bit::<IRREV>(
                load4(&b[0..4]),
                load4(&b[4..8]),
                load4(&b[8..12]),
                load4(&b[12..16]),
                dc,
            );
            let v2 = poppler_u8x16_8bit::<IRREV>(
                load4(&c[0..4]),
                load4(&c[4..8]),
                load4(&c[8..12]),
                load4(&c[12..16]),
                dc,
            );
            let o0 = v128_or(
                v128_or(i8x16_swizzle(v0, m00), i8x16_swizzle(v1, m01)),
                i8x16_swizzle(v2, m02),
            );
            let o1 = v128_or(
                v128_or(i8x16_swizzle(v0, m10), i8x16_swizzle(v1, m11)),
                i8x16_swizzle(v2, m12),
            );
            let o2 = v128_or(
                v128_or(i8x16_swizzle(v0, m20), i8x16_swizzle(v1, m21)),
                i8x16_swizzle(v2, m22),
            );
            let (p0, rest) = dst.split_at_mut(16);
            let (p1, p2) = rest.split_at_mut(16);
            store16_u8(o0, p0.try_into().unwrap());
            store16_u8(o1, p1.try_into().unwrap());
            store16_u8(o2, p2.try_into().unwrap());
        }
        count * 16
    }

    #[inline(always)]
    pub(crate) fn pack_poppler_8bit_rgb_mct_simd<const IRREV: bool>(
        s0: &[f32],
        s1: &[f32],
        s2: &[f32],
        out: &mut [u8],
    ) {
        let dc = f32x4_splat(128.0);
        let c_cr_r = f32x4_splat(1.402);
        let c_cr_g = f32x4_splat(-0.71414);
        let c_cb_g = f32x4_splat(-0.34413);
        let c_cb_b = f32x4_splat(1.772);
        let c_quarter = f32x4_splat(0.25);
        let m00 = load16_u8_mask(THREE_WAY[0][0]);
        let m01 = load16_u8_mask(THREE_WAY[0][1]);
        let m02 = load16_u8_mask(THREE_WAY[0][2]);
        let m10 = load16_u8_mask(THREE_WAY[1][0]);
        let m11 = load16_u8_mask(THREE_WAY[1][1]);
        let m12 = load16_u8_mask(THREE_WAY[1][2]);
        let m20 = load16_u8_mask(THREE_WAY[2][0]);
        let m21 = load16_u8_mask(THREE_WAY[2][1]);
        let m22 = load16_u8_mask(THREE_WAY[2][2]);

        let mct4 = |y0: v128, y1: v128, y2: v128| -> (v128, v128, v128) {
            if IRREV {
                let i0 = f32x4_add(f32x4_mul(y2, c_cr_r), y0);
                let i1 = f32x4_add(f32x4_mul(y2, c_cr_g), f32x4_add(f32x4_mul(y1, c_cb_g), y0));
                let i2 = f32x4_add(f32x4_mul(y1, c_cb_b), y0);
                (i0, i1, i2)
            } else {
                let i1 = f32x4_sub(y0, f32x4_floor(f32x4_mul(f32x4_add(y2, y1), c_quarter)));
                let i0 = f32x4_add(y2, i1);
                let i2 = f32x4_add(y1, i1);
                (i0, i1, i2)
            }
        };

        let process_16 = |a: &[f32; 16], b: &[f32; 16], c: &[f32; 16], dst: &mut [u8; 48]| {
            let (r0, g0, b0) = mct4(load4(&a[0..4]), load4(&b[0..4]), load4(&c[0..4]));
            let (r1, g1, b1) = mct4(load4(&a[4..8]), load4(&b[4..8]), load4(&c[4..8]));
            let (r2, g2, b2) = mct4(load4(&a[8..12]), load4(&b[8..12]), load4(&c[8..12]));
            let (r3, g3, b3) = mct4(load4(&a[12..16]), load4(&b[12..16]), load4(&c[12..16]));
            let v0 = poppler_u8x16_8bit::<IRREV>(r0, r1, r2, r3, dc);
            let v1 = poppler_u8x16_8bit::<IRREV>(g0, g1, g2, g3, dc);
            let v2 = poppler_u8x16_8bit::<IRREV>(b0, b1, b2, b3, dc);
            let o0 = v128_or(
                v128_or(i8x16_swizzle(v0, m00), i8x16_swizzle(v1, m01)),
                i8x16_swizzle(v2, m02),
            );
            let o1 = v128_or(
                v128_or(i8x16_swizzle(v0, m10), i8x16_swizzle(v1, m11)),
                i8x16_swizzle(v2, m12),
            );
            let o2 = v128_or(
                v128_or(i8x16_swizzle(v0, m20), i8x16_swizzle(v1, m21)),
                i8x16_swizzle(v2, m22),
            );
            let (p0, rest) = dst.split_at_mut(16);
            let (p1, p2) = rest.split_at_mut(16);
            store16_u8(o0, p0.try_into().unwrap());
            store16_u8(o1, p1.try_into().unwrap());
            store16_u8(o2, p2.try_into().unwrap());
        };

        let n = s0.len().min(s1.len()).min(s2.len()).min(out.len() / 3);
        let blocks = (n / 16) * 16;
        let (c0_chunks, _) = s0[..blocks].as_chunks::<16>();
        let (c1_chunks, _) = s1[..blocks].as_chunks::<16>();
        let (c2_chunks, _) = s2[..blocks].as_chunks::<16>();
        let (out_chunks, _) = out[..blocks * 3].as_chunks_mut::<48>();

        for (((a, b), c), dst) in c0_chunks
            .iter()
            .zip(c1_chunks)
            .zip(c2_chunks)
            .zip(out_chunks.iter_mut())
        {
            process_16(a, b, c, dst);
        }

        let rem = n - blocks;
        if rem > 0 {
            let mut t0 = [0.0_f32; 16];
            let mut t1 = [0.0_f32; 16];
            let mut t2 = [0.0_f32; 16];
            t0[..rem].copy_from_slice(&s0[blocks..n]);
            t1[..rem].copy_from_slice(&s1[blocks..n]);
            t2[..rem].copy_from_slice(&s2[blocks..n]);
            let mut tmp = [0_u8; 48];
            process_16(&t0, &t1, &t2, &mut tmp);
            out[blocks * 3..n * 3].copy_from_slice(&tmp[..rem * 3]);
        }
    }

    #[inline(always)]
    pub(crate) fn dequantize_stripe_rows<S: Simd, const SHIFT_RIGHT_1: bool, const SCALE: bool>(
        _simd: S,
        stripe_slice: &[u32],
        r0: &mut [f32],
        r1: &mut [f32],
        r2: &mut [f32],
        r3: &mut [f32],
        step: f32,
    ) {
        let mask_mag = i32x4_splat(0x7FFF_FFFF);
        let step_v = f32x4_splat(step);
        let convert4 = |ci: v128| -> v128 {
            let sign_mask = i32x4_shr(ci, 31);
            let mag = if SHIFT_RIGHT_1 {
                i32x4_shr(v128_and(ci, mask_mag), 1)
            } else {
                v128_and(ci, mask_mag)
            };
            let signed = i32x4_sub(v128_xor(mag, sign_mask), sign_mask);
            let f = f32x4_convert_i32x4(signed);
            if SCALE { f32x4_mul(f, step_v) } else { f }
        };

        let (chunks16, tail_u32) = stripe_slice.as_chunks::<16>();
        let (r0_chunks, r0_tail) = r0.as_chunks_mut::<4>();
        let (r1_chunks, r1_tail) = r1.as_chunks_mut::<4>();
        let (r2_chunks, r2_tail) = r2.as_chunks_mut::<4>();
        let (r3_chunks, r3_tail) = r3.as_chunks_mut::<4>();

        for ((((src, d0), d1), d2), d3) in chunks16
            .iter()
            .zip(r0_chunks)
            .zip(r1_chunks)
            .zip(r2_chunks)
            .zip(r3_chunks)
        {
            let v0 = i32x4(src[0] as i32, src[1] as i32, src[2] as i32, src[3] as i32);
            let v1 = i32x4(src[4] as i32, src[5] as i32, src[6] as i32, src[7] as i32);
            let v2 = i32x4(src[8] as i32, src[9] as i32, src[10] as i32, src[11] as i32);
            let v3 = i32x4(
                src[12] as i32,
                src[13] as i32,
                src[14] as i32,
                src[15] as i32,
            );
            let v01_lo = u32x4_shuffle::<0, 4, 1, 5>(v0, v1);
            let v23_lo = u32x4_shuffle::<0, 4, 1, 5>(v2, v3);
            let v01_hi = u32x4_shuffle::<2, 6, 3, 7>(v0, v1);
            let v23_hi = u32x4_shuffle::<2, 6, 3, 7>(v2, v3);
            let u0 = u32x4_shuffle::<0, 1, 4, 5>(v01_lo, v23_lo);
            let u1 = u32x4_shuffle::<2, 3, 6, 7>(v01_lo, v23_lo);
            let u2 = u32x4_shuffle::<0, 1, 4, 5>(v01_hi, v23_hi);
            let u3 = u32x4_shuffle::<2, 3, 6, 7>(v01_hi, v23_hi);
            store4(convert4(u0), d0);
            store4(convert4(u1), d1);
            store4(convert4(u2), d2);
            store4(convert4(u3), d3);
        }

        for ((((c, d0), d1), d2), d3) in tail_u32
            .as_chunks::<4>()
            .0
            .iter()
            .zip(r0_tail)
            .zip(r1_tail)
            .zip(r2_tail)
            .zip(r3_tail)
        {
            *d0 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[0], step);
            *d1 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[1], step);
            *d2 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[2], step);
            *d3 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[3], step);
        }
    }

    #[inline(always)]
    pub(crate) fn round_and_interleave<S: Simd, const N: usize>(
        _simd: S,
        channels: [&[f32; 16]; N],
        scale: f32,
        out: &mut [u8],
    ) {
        let scale_v = f32x4_splat(scale);
        let half_v = f32x4_splat(0.5);
        let to_u8 = |src: &[f32; 16]| -> v128 {
            let a = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(load4(&src[0..4]), scale_v), half_v));
            let b = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(load4(&src[4..8]), scale_v), half_v));
            let c =
                i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(load4(&src[8..12]), scale_v), half_v));
            let d =
                i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(load4(&src[12..16]), scale_v), half_v));
            u8x16_narrow_i16x8(i16x8_narrow_i32x4(a, b), i16x8_narrow_i32x4(c, d))
        };
        match N {
            1 => store16_u8(to_u8(channels[0]), out.try_into().unwrap()),
            3 => {
                let v0 = to_u8(channels[0]);
                let v1 = to_u8(channels[1]);
                let v2 = to_u8(channels[2]);
                for (o, [i0, i1, i2]) in out.as_chunks_mut::<16>().0.iter_mut().zip(THREE_WAY) {
                    let interleaved = v128_or(
                        v128_or(
                            i8x16_swizzle(v0, load16_u8_mask(i0)),
                            i8x16_swizzle(v1, load16_u8_mask(i1)),
                        ),
                        i8x16_swizzle(v2, load16_u8_mask(i2)),
                    );
                    store16_u8(interleaved, o);
                }
            }
            _ => {
                for (i, pixel) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
                    for (value, channel) in pixel.iter_mut().zip(channels) {
                        *value = super::round_to_u8(channel[i] * scale);
                    }
                }
            }
        }
    }

    /// WASM SIMD128 dispatch.
    #[macro_export]
    macro_rules! simd_dispatch {
        ($level:expr, $simd:ident => $body:expr) => {{
            let _ = $level;
            let $simd = $crate::math::WasmSimd;
            $body
        }};
    }

    pub(crate) use simd_dispatch as dispatch;
}

#[cfg(all(
    not(feature = "simd"),
    not(all(target_arch = "wasm32", target_feature = "simd128"))
))]
mod inner {
    use super::SIMD_WIDTH;
    use core::marker::PhantomData;
    use core::ops::{Add, AddAssign, DivAssign, Mul, MulAssign, Sub, SubAssign};

    pub(crate) trait Simd: Copy + Clone {}

    #[derive(Copy, Clone)]
    pub(crate) struct ScalarSimd;
    impl Simd for ScalarSimd {}

    pub(crate) struct Level;
    impl Level {
        #[inline(always)]
        pub(crate) fn new() -> Self {
            Self
        }
    }

    #[derive(Copy, Clone)]
    #[allow(non_camel_case_types)]
    #[repr(C, align(32))]
    pub(crate) struct f32x8<S: Simd> {
        val: [f32; SIMD_WIDTH],
        _marker: PhantomData<S>,
    }

    impl<S: Simd> f32x8<S> {
        #[inline(always)]
        pub(crate) fn from_slice(_simd: S, slice: &[f32]) -> Self {
            let mut val = [0.0_f32; SIMD_WIDTH];
            val.copy_from_slice(&slice[..SIMD_WIDTH]);
            Self {
                val,
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn splat(_simd: S, value: f32) -> Self {
            Self {
                val: [value; SIMD_WIDTH],
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn mul_add(self, mul: Self, addend: Self) -> Self {
            let result =
                core::array::from_fn(|i| super::mul_add(self.val[i], mul.val[i], addend.val[i]));
            Self {
                val: result,
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn mul_add_exact(self, mul: Self, addend: Self) -> Self {
            let result = core::array::from_fn(|i| {
                super::fma_f32_exact(self.val[i], mul.val[i], addend.val[i])
            });
            Self {
                val: result,
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn floor(self) -> Self {
            let result = core::array::from_fn(|i| super::floor_f32(self.val[i]));
            Self {
                val: result,
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn store(self, slice: &mut [f32]) {
            slice[..SIMD_WIDTH].copy_from_slice(&self.val);
        }

        #[inline(always)]
        pub(crate) fn zip_low(self, other: Self) -> Self {
            Self {
                val: [
                    self.val[0],
                    other.val[0],
                    self.val[1],
                    other.val[1],
                    self.val[2],
                    other.val[2],
                    self.val[3],
                    other.val[3],
                ],
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn zip_high(self, other: Self) -> Self {
            Self {
                val: [
                    self.val[4],
                    other.val[4],
                    self.val[5],
                    other.val[5],
                    self.val[6],
                    other.val[6],
                    self.val[7],
                    other.val[7],
                ],
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn min(self, other: Self) -> Self {
            let result = core::array::from_fn(|i| super::min_f32(self.val[i], other.val[i]));
            Self {
                val: result,
                _marker: PhantomData,
            }
        }

        #[inline(always)]
        pub(crate) fn max(self, other: Self) -> Self {
            let result = core::array::from_fn(|i| super::max_f32(self.val[i], other.val[i]));
            Self {
                val: result,
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Add for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn add(self, rhs: Self) -> Self {
            let result = core::array::from_fn(|i| self.val[i] + rhs.val[i]);
            Self {
                val: result,
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Sub for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn sub(self, rhs: Self) -> Self {
            let result = core::array::from_fn(|i| self.val[i] - rhs.val[i]);
            Self {
                val: result,
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Mul for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn mul(self, rhs: Self) -> Self {
            let result = core::array::from_fn(|i| self.val[i] * rhs.val[i]);
            Self {
                val: result,
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Add<f32> for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn add(self, rhs: f32) -> Self {
            let result = core::array::from_fn(|i| self.val[i] + rhs);
            Self {
                val: result,
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> Mul<f32> for f32x8<S> {
        type Output = Self;
        #[inline(always)]
        fn mul(self, rhs: f32) -> Self {
            let result = core::array::from_fn(|i| self.val[i] * rhs);
            Self {
                val: result,
                _marker: PhantomData,
            }
        }
    }

    impl<S: Simd> AddAssign for f32x8<S> {
        #[inline(always)]
        fn add_assign(&mut self, rhs: Self) {
            for i in 0..SIMD_WIDTH {
                self.val[i] += rhs.val[i];
            }
        }
    }

    impl<S: Simd> SubAssign for f32x8<S> {
        #[inline(always)]
        fn sub_assign(&mut self, rhs: Self) {
            for i in 0..SIMD_WIDTH {
                self.val[i] -= rhs.val[i];
            }
        }
    }

    impl<S: Simd> MulAssign<f32> for f32x8<S> {
        #[inline(always)]
        fn mul_assign(&mut self, rhs: f32) {
            for i in 0..SIMD_WIDTH {
                self.val[i] *= rhs;
            }
        }
    }

    impl<S: Simd> DivAssign<f32> for f32x8<S> {
        #[inline(always)]
        fn div_assign(&mut self, rhs: f32) {
            for i in 0..SIMD_WIDTH {
                self.val[i] /= rhs;
            }
        }
    }

    #[inline(always)]
    pub(crate) fn round_and_interleave<S: Simd, const N: usize>(
        _simd: S,
        channels: [&[f32; 16]; N],
        scale: f32,
        out: &mut [u8],
    ) {
        for (i, pixel) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
            for (value, channel) in pixel.iter_mut().zip(channels) {
                *value = super::round_to_u8(channel[i] * scale);
            }
        }
    }

    #[inline(always)]
    pub(crate) fn pack_poppler_8bit_gray_simd<const IRREV: bool>(
        _src: &[f32],
        _out: &mut [u8],
    ) -> usize {
        0
    }

    #[inline(always)]
    pub(crate) fn pack_poppler_8bit_rgb_simd<const IRREV: bool>(
        _s0: &[f32],
        _s1: &[f32],
        _s2: &[f32],
        _out: &mut [u8],
    ) -> usize {
        0
    }

    pub(crate) fn pack_poppler_8bit_rgb_mct_simd<const IRREV: bool>(
        s0: &[f32],
        s1: &[f32],
        s2: &[f32],
        out: &mut [u8],
    ) {
        let n = s0.len().min(s1.len()).min(s2.len()).min(out.len() / 3);
        for (((dst, &y0), &y1), &y2) in out[..n * 3]
            .chunks_exact_mut(3)
            .zip(&s0[..n])
            .zip(&s1[..n])
            .zip(&s2[..n])
        {
            let (i0, i1, i2) = if IRREV {
                let i0 = super::mul_add(y2, 1.402, y0);
                let i1 = super::mul_add(y2, -0.71414, super::mul_add(y1, -0.34413, y0));
                let i2 = super::mul_add(y1, 1.772, y0);
                (i0, i1, i2)
            } else {
                let i1 = y0 - super::floor_f32((y2 + y1) * 0.25);
                let i0 = y2 + i1;
                let i2 = y1 + i1;
                (i0, i1, i2)
            };
            dst[0] = super::to_poppler_8bit_scalar::<IRREV>(i0);
            dst[1] = super::to_poppler_8bit_scalar::<IRREV>(i1);
            dst[2] = super::to_poppler_8bit_scalar::<IRREV>(i2);
        }
    }

    #[inline(always)]
    pub(crate) fn dequantize_stripe_rows<S: Simd, const SHIFT_RIGHT_1: bool, const SCALE: bool>(
        _simd: S,
        stripe_slice: &[u32],
        r0: &mut [f32],
        r1: &mut [f32],
        r2: &mut [f32],
        r3: &mut [f32],
        step: f32,
    ) {
        for ((((c, d0), d1), d2), d3) in stripe_slice
            .as_chunks::<4>()
            .0
            .iter()
            .zip(r0)
            .zip(r1)
            .zip(r2)
            .zip(r3)
        {
            *d0 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[0], step);
            *d1 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[1], step);
            *d2 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[2], step);
            *d3 = super::dequantize_coeff_scalar::<SHIFT_RIGHT_1, SCALE>(c[3], step);
        }
    }

    /// Scalar fallback for SIMD dispatch.
    #[macro_export]
    macro_rules! simd_dispatch {
        ($level:expr, $simd:ident => $body:expr) => {{
            let _ = $level;
            let $simd = $crate::math::ScalarSimd;
            $body
        }};
    }

    pub(crate) use simd_dispatch as dispatch;
}

#[inline(always)]
pub(crate) fn fma_f32_exact(a: f32, b: f32, c: f32) -> f32 {
    #[cfg(feature = "std")]
    {
        f32::mul_add(a, b, c)
    }
    #[cfg(not(feature = "std"))]
    {
        ((a as f64) * (b as f64) + (c as f64)) as f32
    }
}

#[inline(always)]
pub(crate) fn dequantize_coeff_scalar<const SHIFT_RIGHT_1: bool, const SCALE: bool>(
    c: u32,
    step: f32,
) -> f32 {
    let ci = c as i32;
    let sign_mask = ci >> 31;
    let mag = if SHIFT_RIGHT_1 {
        (ci & 0x7FFF_FFFF) >> 1
    } else {
        ci & 0x7FFF_FFFF
    };
    let signed = (mag ^ sign_mask).wrapping_sub(sign_mask);
    let f = signed as f32;
    if SCALE { f * step } else { f }
}

#[inline(always)]
#[allow(dead_code)]
pub(crate) fn to_poppler_8bit_scalar<const IRREV: bool>(v: f32) -> u8 {
    let val: i32 = if IRREV {
        if v > i32::MAX as f32 {
            i32::MAX
        } else if v < i32::MIN as f32 {
            i32::MIN
        } else {
            #[cfg(feature = "std")]
            {
                v.round_ties_even() as i32
            }
            #[cfg(not(feature = "std"))]
            {
                let f = floor_f32(v);
                let frac = v - f;
                if frac > 0.5 || (frac == 0.5 && (f as i32 & 1) != 0) {
                    (f as i32).saturating_add(1)
                } else {
                    f as i32
                }
            }
        }
    } else {
        v as i32
    };
    val.saturating_add(128).clamp(0, 255) as u8
}

#[inline(always)]
#[allow(dead_code)]
pub(crate) fn mul_add(a: f32, b: f32, c: f32) -> f32 {
    #[cfg(all(
        feature = "std",
        any(
            all(
                any(target_arch = "x86", target_arch = "x86_64"),
                target_feature = "fma"
            ),
            all(target_arch = "aarch64", target_feature = "neon")
        )
    ))]
    {
        f32::mul_add(a, b, c)
    }
    #[cfg(not(all(
        feature = "std",
        any(
            all(
                any(target_arch = "x86", target_arch = "x86_64"),
                target_feature = "fma"
            ),
            all(target_arch = "aarch64", target_feature = "neon")
        )
    )))]
    {
        a * b + c
    }
}

#[inline(always)]
pub(crate) fn floor_f32(x: f32) -> f32 {
    #[cfg(feature = "std")]
    {
        x.floor()
    }
    #[cfg(not(feature = "std"))]
    {
        let xi = x as i32;
        let xf = xi as f32;
        if x < xf { xf - 1.0 } else { xf }
    }
}

#[inline(always)]
pub(crate) fn round_to_u8(x: f32) -> u8 {
    (x + 0.5) as u8
}

#[inline(always)]
#[allow(dead_code)]
pub(crate) fn min_f32(a: f32, b: f32) -> f32 {
    #[cfg(feature = "std")]
    {
        a.min(b)
    }
    #[cfg(not(feature = "std"))]
    {
        if a < b { a } else { b }
    }
}

#[inline(always)]
#[allow(dead_code)]
pub(crate) fn max_f32(a: f32, b: f32) -> f32 {
    #[cfg(feature = "std")]
    {
        a.max(b)
    }
    #[cfg(not(feature = "std"))]
    {
        if a > b { a } else { b }
    }
}

pub(crate) use inner::*;

#[derive(Debug, Clone)]
pub(crate) struct SimdBuffer<const N: usize> {
    data: Vec<f32>,
    original_len: usize,
}

impl<const N: usize> SimdBuffer<N> {
    pub(crate) fn try_new(mut data: Vec<f32>) -> crate::error::Result<Self> {
        let original_len = data.len();
        let padded_len = Self::checked_padded_len(original_len)?;
        if padded_len > original_len {
            data.try_reserve(padded_len - original_len)
                .map_err(|_| crate::error::ValidationError::ImageTooLarge)?;
            data.resize(padded_len, 0.0);
        }
        Ok(Self { data, original_len })
    }

    pub(crate) fn try_zeros(original_len: usize) -> crate::error::Result<Self> {
        let padded_len = Self::checked_padded_len(original_len)?;
        let mut data = Vec::new();
        data.try_reserve_exact(padded_len)
            .map_err(|_| crate::error::ValidationError::ImageTooLarge)?;
        data.resize(padded_len, 0.0);
        Ok(Self { data, original_len })
    }

    pub(crate) fn truncated(&self) -> &[f32] {
        &self.data[..self.original_len]
    }

    pub(crate) fn try_reset_zeros(&mut self, original_len: usize) -> crate::error::Result<()> {
        let padded_len = Self::checked_padded_len(original_len)?;
        if self.data.capacity() < padded_len {
            let mut fresh = Vec::new();
            fresh
                .try_reserve_exact(padded_len)
                .map_err(|_| crate::error::ValidationError::ImageTooLarge)?;
            fresh.resize(padded_len, 0.0);
            self.data = fresh;
        } else {
            self.data.clear();
            self.data.resize(padded_len, 0.0);
        }
        self.original_len = original_len;
        Ok(())
    }

    pub(crate) fn try_swap_from_vec(
        &mut self,
        src: &mut Vec<f32>,
        original_len: usize,
    ) -> crate::error::Result<()> {
        let padded_len = Self::checked_padded_len(original_len)?;
        if src.len() < padded_len {
            src.try_reserve(padded_len - src.len())
                .map_err(|_| crate::error::ValidationError::ImageTooLarge)?;
            src.resize(padded_len, 0.0);
        } else {
            src.truncate(padded_len);
        }
        core::mem::swap(&mut self.data, src);
        self.original_len = original_len;
        Ok(())
    }

    fn checked_padded_len(original_len: usize) -> crate::error::Result<usize> {
        let remainder = original_len % N;
        let padding = N - remainder;
        original_len
            .checked_add(padding)
            .ok_or_else(|| crate::error::ValidationError::ImageTooLarge.into())
    }
}

impl<const N: usize> core::ops::Deref for SimdBuffer<N> {
    type Target = [f32];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl<const N: usize> core::ops::DerefMut for SimdBuffer<N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_add_exact_matches_scalar_fma() {
        let weights = [
            -0.443_506_852_f32,
            -0.882_911_075_f32,
            0.052_980_118_f32,
            1.586_134_342_f32,
            1.0_f32,
            -1.0_f32,
            0.0_f32,
            -0.0_f32,
        ];
        let a_vals = [
            1.000_000_1_f32,
            -127.5_f32,
            128.25_f32,
            0.333_333_34_f32,
            1e-20_f32,
            -1e6_f32,
            16_777_215.0_f32,
            -0.000_122_070_31_f32,
        ];
        let c_vals = [
            -0.443_506_9_f32,
            112.571_16_f32,
            -6.794_7_f32,
            -0.528_711_44_f32,
            -1e-20_f32,
            1e6_f32,
            0.5_f32,
            0.0_f32,
        ];

        let mut simd_out = [0.0_f32; SIMD_WIDTH];
        dispatch!(Level::new(), simd => {
            let a = f32x8::from_slice(simd, &a_vals);
            let b = f32x8::from_slice(simd, &weights);
            let c = f32x8::from_slice(simd, &c_vals);
            a.mul_add_exact(b, c).store(&mut simd_out);
        });

        for i in 0..SIMD_WIDTH {
            let expected = fma_f32_exact(a_vals[i], weights[i], c_vals[i]);
            assert_eq!(
                simd_out[i].to_bits(),
                expected.to_bits(),
                "lane {i} mismatch: simd={} ({:#x}) vs scalar={} ({:#x})",
                simd_out[i],
                simd_out[i].to_bits(),
                expected,
                expected.to_bits()
            );
        }
    }

    fn test_sample_values(len: usize) -> Vec<f32> {
        let edge = [
            -1e30_f32, -129.0, -128.6, -128.5, -128.4, -128.0, -127.5, -2.5, -1.5, -0.5, -0.1,
            -0.0, 0.0, 0.1, 0.5, 1.5, 2.5, 126.5, 127.0, 127.4, 127.5, 127.6, 128.0, 1e30,
        ];
        (0..len)
            .map(|i| {
                if i < edge.len() {
                    edge[i]
                } else {
                    ((i as i32 * 37) % 300 - 150) as f32 * 0.875 + ((i % 7) as f32 - 3.0) * 0.25
                }
            })
            .collect()
    }

    #[test]
    fn pack_poppler_8bit_gray_matches_scalar() {
        for len in [0, 1, 15, 16, 17, 31, 32, 33, 100] {
            let src = test_sample_values(len);

            for irrev in [true, false] {
                let mut out = vec![0xAA_u8; len];
                let processed = if irrev {
                    pack_poppler_8bit_gray_simd::<true>(&src, &mut out)
                } else {
                    pack_poppler_8bit_gray_simd::<false>(&src, &mut out)
                };
                for i in processed..len {
                    out[i] = if irrev {
                        to_poppler_8bit_scalar::<true>(src[i])
                    } else {
                        to_poppler_8bit_scalar::<false>(src[i])
                    };
                }
                let expected: Vec<u8> = src
                    .iter()
                    .map(|&v| {
                        if irrev {
                            to_poppler_8bit_scalar::<true>(v)
                        } else {
                            to_poppler_8bit_scalar::<false>(v)
                        }
                    })
                    .collect();
                assert_eq!(out, expected, "gray mismatch len={len} irrev={irrev}");
            }
        }
    }

    #[test]
    fn pack_poppler_8bit_rgb_matches_scalar() {
        for len in [0, 1, 15, 16, 17, 32, 49, 64] {
            let s0 = test_sample_values(len);
            let s1: Vec<f32> = (0..len)
                .map(|i| ((i as i32 * 53) % 280 - 140) as f32 * 0.5)
                .collect();
            let s2: Vec<f32> = (0..len)
                .map(|i| ((i as i32 * 19) % 280 - 140) as f32 * 0.75)
                .collect();

            for irrev in [true, false] {
                let mut out = vec![0xAA_u8; len * 3];
                let processed = if irrev {
                    pack_poppler_8bit_rgb_simd::<true>(&s0, &s1, &s2, &mut out)
                } else {
                    pack_poppler_8bit_rgb_simd::<false>(&s0, &s1, &s2, &mut out)
                };
                for i in processed..len {
                    let (f0, f1, f2) = (s0[i], s1[i], s2[i]);
                    if irrev {
                        out[i * 3] = to_poppler_8bit_scalar::<true>(f0);
                        out[i * 3 + 1] = to_poppler_8bit_scalar::<true>(f1);
                        out[i * 3 + 2] = to_poppler_8bit_scalar::<true>(f2);
                    } else {
                        out[i * 3] = to_poppler_8bit_scalar::<false>(f0);
                        out[i * 3 + 1] = to_poppler_8bit_scalar::<false>(f1);
                        out[i * 3 + 2] = to_poppler_8bit_scalar::<false>(f2);
                    }
                }
                let mut expected = vec![0_u8; len * 3];
                for i in 0..len {
                    if irrev {
                        expected[i * 3] = to_poppler_8bit_scalar::<true>(s0[i]);
                        expected[i * 3 + 1] = to_poppler_8bit_scalar::<true>(s1[i]);
                        expected[i * 3 + 2] = to_poppler_8bit_scalar::<true>(s2[i]);
                    } else {
                        expected[i * 3] = to_poppler_8bit_scalar::<false>(s0[i]);
                        expected[i * 3 + 1] = to_poppler_8bit_scalar::<false>(s1[i]);
                        expected[i * 3 + 2] = to_poppler_8bit_scalar::<false>(s2[i]);
                    }
                }
                assert_eq!(out, expected, "rgb mismatch len={len} irrev={irrev}");
            }
        }
    }

    #[test]
    fn pack_poppler_8bit_rgb_mct_matches_unfused() {
        for len in [1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
            let s0: Vec<f32> = (0..len)
                .map(|i| ((i as i32 * 29) % 256 - 128) as f32)
                .collect();
            let s1: Vec<f32> = (0..len)
                .map(|i| ((i as i32 * 41) % 256 - 128) as f32)
                .collect();
            let s2: Vec<f32> = (0..len)
                .map(|i| ((i as i32 * 67) % 256 - 128) as f32)
                .collect();

            for irrev in [true, false] {
                let mut fused = vec![0_u8; len * 3];
                if irrev {
                    pack_poppler_8bit_rgb_mct_simd::<true>(&s0, &s1, &s2, &mut fused);
                } else {
                    pack_poppler_8bit_rgb_mct_simd::<false>(&s0, &s1, &s2, &mut fused);
                }

                // Reference: unfused f32x8 MCT over padded SimdBuffers, then scalar poppler pack.
                let mut b0 = SimdBuffer::<8>::try_new(s0.clone()).unwrap();
                let mut b1 = SimdBuffer::<8>::try_new(s1.clone()).unwrap();
                let mut b2 = SimdBuffer::<8>::try_new(s2.clone()).unwrap();
                dispatch!(Level::new(), simd => {
                    for ((y0, y1), y2) in b0
                        .as_chunks_mut::<8>()
                        .0
                        .iter_mut()
                        .zip(b1.as_chunks_mut::<8>().0)
                        .zip(b2.as_chunks_mut::<8>().0)
                    {
                        let y_0 = f32x8::from_slice(simd, y0);
                        let y_1 = f32x8::from_slice(simd, y1);
                        let y_2 = f32x8::from_slice(simd, y2);
                        let (i0, i1, i2) = if irrev {
                            let i0 = y_2.mul_add(f32x8::splat(simd, 1.402), y_0);
                            let i1 = y_2.mul_add(
                                f32x8::splat(simd, -0.71414),
                                y_1.mul_add(f32x8::splat(simd, -0.34413), y_0),
                            );
                            let i2 = y_1.mul_add(f32x8::splat(simd, 1.772), y_0);
                            (i0, i1, i2)
                        } else {
                            let i1 = y_0 - ((y_2 + y_1) * 0.25).floor();
                            (y_2 + i1, i1, y_1 + i1)
                        };
                        i0.store(y0);
                        i1.store(y1);
                        i2.store(y2);
                    }
                });
                let mut unfused = vec![0_u8; len * 3];
                for i in 0..len {
                    if irrev {
                        unfused[i * 3] = to_poppler_8bit_scalar::<true>(b0[i]);
                        unfused[i * 3 + 1] = to_poppler_8bit_scalar::<true>(b1[i]);
                        unfused[i * 3 + 2] = to_poppler_8bit_scalar::<true>(b2[i]);
                    } else {
                        unfused[i * 3] = to_poppler_8bit_scalar::<false>(b0[i]);
                        unfused[i * 3 + 1] = to_poppler_8bit_scalar::<false>(b1[i]);
                        unfused[i * 3 + 2] = to_poppler_8bit_scalar::<false>(b2[i]);
                    }
                }
                assert_eq!(fused, unfused, "fused MCT mismatch len={len} irrev={irrev}");
            }
        }
    }

    #[test]
    fn dequantize_stripe_rows_matches_scalar() {
        let step = 0.031_25_f32 * 1.375;
        for cb_w in [1, 3, 4, 5, 7, 8, 13, 16, 17, 64] {
            let mut stripe = Vec::with_capacity(cb_w * 4);
            for i in 0..cb_w * 4 {
                let raw = match i {
                    0 => 0_u32,
                    1 => 0x8000_0000_u32,
                    2 => 0x7FFF_FFFF_u32,
                    3 => 0xFFFF_FFFF_u32,
                    _ => {
                        let sign = ((i & 1) as u32) << 31;
                        let mag = ((i as u32 * 1_103_515_245).wrapping_add(12345)) & 0x00FF_FFFF;
                        sign | mag
                    }
                };
                stripe.push(raw);
            }

            macro_rules! check_mode {
                ($shift:expr, $scale:expr) => {{
                    let mut r0 = vec![0.0_f32; cb_w];
                    let mut r1 = vec![0.0_f32; cb_w];
                    let mut r2 = vec![0.0_f32; cb_w];
                    let mut r3 = vec![0.0_f32; cb_w];
                    dispatch!(Level::new(), simd => {
                        dequantize_stripe_rows::<_, $shift, $scale>(
                            simd, &stripe, &mut r0, &mut r1, &mut r2, &mut r3, step,
                        );
                    });
                    for x in 0..cb_w {
                        assert_eq!(
                            r0[x].to_bits(),
                            dequantize_coeff_scalar::<$shift, $scale>(stripe[x * 4], step).to_bits()
                        );
                        assert_eq!(
                            r1[x].to_bits(),
                            dequantize_coeff_scalar::<$shift, $scale>(stripe[x * 4 + 1], step)
                                .to_bits()
                        );
                        assert_eq!(
                            r2[x].to_bits(),
                            dequantize_coeff_scalar::<$shift, $scale>(stripe[x * 4 + 2], step)
                                .to_bits()
                        );
                        assert_eq!(
                            r3[x].to_bits(),
                            dequantize_coeff_scalar::<$shift, $scale>(stripe[x * 4 + 3], step)
                                .to_bits()
                        );
                    }
                }};
            }

            check_mode!(false, true);
            check_mode!(true, false);
            check_mode!(true, true);
        }
    }
}
