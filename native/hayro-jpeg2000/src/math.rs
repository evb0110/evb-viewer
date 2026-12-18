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
            let mut a = [0.0f32; SIMD_WIDTH];
            let mut b = [0.0f32; SIMD_WIDTH];
            let mut c = [0.0f32; SIMD_WIDTH];
            self.inner.store_slice(&mut a);
            mul.inner.store_slice(&mut b);
            addend.inner.store_slice(&mut c);
            let mut out = [0.0f32; SIMD_WIDTH];
            for i in 0..SIMD_WIDTH {
                out[i] = super::fma_f32_exact(a[i], b[i], c[i]);
            }
            Self::from_slice(self.inner.simd, &out)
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
}

#[cfg(all(
    not(feature = "simd"),
    target_arch = "wasm32",
    target_feature = "simd128"
))]
mod inner {
    use core::arch::wasm32::{
        f32x4, f32x4_add, f32x4_demote_f64x2_zero, f32x4_div, f32x4_extract_lane, f32x4_floor,
        f32x4_max, f32x4_min, f32x4_mul, f32x4_nearest, f32x4_splat, f32x4_sub, f64x2_add,
        f64x2_mul, f64x2_promote_low_f32x4, i8x16_swizzle, i16x8_narrow_i32x4, i32x4_shuffle,
        i32x4_trunc_sat_f32x4, u8x16, u8x16_extract_lane, u8x16_narrow_i16x8, v128, v128_or,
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
    fn poppler_u8x16_8bit(src: &[f32; 16], dc: v128) -> v128 {
        let a = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_nearest(load4(&src[0..4])), dc));
        let b = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_nearest(load4(&src[4..8])), dc));
        let c = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_nearest(load4(&src[8..12])), dc));
        let d = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_nearest(load4(&src[12..16])), dc));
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
    pub(crate) fn pack_poppler_8bit_gray_simd(src: &[f32], out: &mut [u8]) -> usize {
        let dc = f32x4_splat(128.0);
        let (src_chunks, _) = src.as_chunks::<16>();
        let (out_chunks, _) = out.as_chunks_mut::<16>();
        for (s, o) in src_chunks.iter().zip(out_chunks.iter_mut()) {
            store16_u8(poppler_u8x16_8bit(s, dc), o);
        }
        src_chunks.len() * 16
    }

    #[inline(always)]
    pub(crate) fn pack_poppler_8bit_rgb_simd(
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

        for (((a, b), c), dst) in c0_chunks
            .iter()
            .zip(c1_chunks)
            .zip(c2_chunks)
            .zip(out_chunks.iter_mut())
        {
            let v0 = poppler_u8x16_8bit(a, dc);
            let v1 = poppler_u8x16_8bit(b, dc);
            let v2 = poppler_u8x16_8bit(c, dc);
            let o0 = v128_or(v128_or(i8x16_swizzle(v0, m00), i8x16_swizzle(v1, m01)), i8x16_swizzle(v2, m02));
            let o1 = v128_or(v128_or(i8x16_swizzle(v0, m10), i8x16_swizzle(v1, m11)), i8x16_swizzle(v2, m12));
            let o2 = v128_or(v128_or(i8x16_swizzle(v0, m20), i8x16_swizzle(v1, m21)), i8x16_swizzle(v2, m22));
            let (p0, rest) = dst.split_at_mut(16);
            let (p1, p2) = rest.split_at_mut(16);
            store16_u8(o0, p0.try_into().unwrap());
            store16_u8(o1, p1.try_into().unwrap());
            store16_u8(o2, p2.try_into().unwrap());
        }
        c0_chunks.len() * 16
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
            let c = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(load4(&src[8..12]), scale_v), half_v));
            let d = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(load4(&src[12..16]), scale_v), half_v));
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
    #[cfg(any(
        all(
            any(target_arch = "x86", target_arch = "x86_64"),
            target_feature = "fma"
        ),
        all(target_arch = "aarch64", target_feature = "neon")
    ))]
    {
        f32::mul_add(a, b, c)
    }
    #[cfg(not(any(
        all(
            any(target_arch = "x86", target_arch = "x86_64"),
            target_feature = "fma"
        ),
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    {
        ((a as f64) * (b as f64) + (c as f64)) as f32
    }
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
    pub(crate) fn new(mut data: Vec<f32>) -> Self {
        let original_len = data.len();
        let padded_len = Self::padded_len(original_len);
        if padded_len > original_len {
            data.resize(padded_len, 0.0);
        }
        Self { data, original_len }
    }

    pub(crate) fn zeros(original_len: usize) -> Self {
        let padded_len = Self::padded_len(original_len);
        let data = vec![0.0; padded_len];
        Self { data, original_len }
    }

    pub(crate) fn truncated(&self) -> &[f32] {
        &self.data[..self.original_len]
    }

    pub(crate) fn swap_from_vec(&mut self, src: &mut Vec<f32>, original_len: usize) {
        let padded_len = Self::padded_len(original_len);
        if src.len() < padded_len {
            src.resize(padded_len, 0.0);
        } else {
            src.truncate(padded_len);
        }
        core::mem::swap(&mut self.data, src);
        self.original_len = original_len;
    }

    fn padded_len(original_len: usize) -> usize {
        let remainder = original_len % N;
        let padding = N - remainder;
        original_len + padding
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
