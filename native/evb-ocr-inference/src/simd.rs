// Modified by EVB Viewer: omitted upstream development fixtures.
//! Small 4-lane `i32` vector abstraction ([`I32x4`]). Integer kernels (JPEG IDCT, color
//! conversion, …) are written once, generically over this trait, and compiled with three implementations:
//!
//! - [`Neon`] (aarch64; NEON is always present),
//! - [`Sse41`] (x86-64; the caller selects it inside a `#[target_feature(enable = "sse4.1")]` function and at runtime
//!   with `is_x86_feature_detected!("sse4.1")` — since Rosetta 2 translates up to SSE4.2 this path
//!   can also be tested on Apple silicon),
//! - [`Sc`] (portable scalar reference; in tests and on other targets).
//!
//! All operations are integer and defined per lane (wrapping add/multiply, arithmetic shift),
//! so the three implementations give bit-identical results; the equality of the kernels with the scalar
//! original code is verified in each kernel's own test.
#![allow(clippy::missing_safety_doc)]
// The JPEG kernels now use per-ISA ports of libjpeg-turbo; the generic layer stays available for other kernels.
#![allow(dead_code, unused_imports)]

/// 4 × i32 vector. The methods are `unsafe`: the NEON/SSE implementations require the target feature and
/// the load/store pointers must be valid for at least 4 elements.
pub(crate) trait I32x4: Copy {
    unsafe fn splat(v: i32) -> Self;
    unsafe fn load(p: *const i32) -> Self;
    unsafe fn store(self, p: *mut i32);
    unsafe fn add(self, b: Self) -> Self;
    unsafe fn sub(self, b: Self) -> Self;
    /// Low 32 bits (wrapping) of the product
    unsafe fn mul(self, b: Self) -> Self;
    unsafe fn and(self, b: Self) -> Self;
    #[allow(dead_code)]
    unsafe fn min(self, b: Self) -> Self;
    unsafe fn max(self, b: Self) -> Self;
    /// `self < b` lane mask (-1 / 0)
    unsafe fn lt(self, b: Self) -> Self;
    unsafe fn shl<const N: i32>(self) -> Self;
    /// Arithmetic right shift
    unsafe fn sar<const N: i32>(self) -> Self;
    /// Per-lane variable logical right shift (the `s` lanes are 0..=31)
    unsafe fn shr_var(self, s: Self) -> Self;
    /// 4×4 transpose: `r[j][i] = a[i][j]`
    unsafe fn transpose(a: [Self; 4]) -> [Self; 4];
}

/// Portable scalar reference (in tests and on targets without SIMD)
#[cfg_attr(any(target_arch = "aarch64", target_arch = "x86_64"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sc(pub [i32; 4]);

impl I32x4 for Sc {
    #[inline(always)]
    unsafe fn splat(v: i32) -> Self {
        Sc([v; 4])
    }
    #[inline(always)]
    unsafe fn load(p: *const i32) -> Self {
        Sc(unsafe { std::ptr::read_unaligned(p as *const [i32; 4]) })
    }
    #[inline(always)]
    unsafe fn store(self, p: *mut i32) {
        unsafe { std::ptr::write_unaligned(p as *mut [i32; 4], self.0) }
    }
    #[inline(always)]
    unsafe fn add(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| self.0[i].wrapping_add(b.0[i])))
    }
    #[inline(always)]
    unsafe fn sub(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| self.0[i].wrapping_sub(b.0[i])))
    }
    #[inline(always)]
    unsafe fn mul(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| self.0[i].wrapping_mul(b.0[i])))
    }
    #[inline(always)]
    unsafe fn and(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| self.0[i] & b.0[i]))
    }
    #[inline(always)]
    unsafe fn min(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| self.0[i].min(b.0[i])))
    }
    #[inline(always)]
    unsafe fn max(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| self.0[i].max(b.0[i])))
    }
    #[inline(always)]
    unsafe fn lt(self, b: Self) -> Self {
        Sc(std::array::from_fn(|i| -((self.0[i] < b.0[i]) as i32)))
    }
    #[inline(always)]
    unsafe fn shl<const N: i32>(self) -> Self {
        Sc(self.0.map(|v| v << N))
    }
    #[inline(always)]
    unsafe fn sar<const N: i32>(self) -> Self {
        Sc(self.0.map(|v| v >> N))
    }
    #[inline(always)]
    unsafe fn shr_var(self, s: Self) -> Self {
        Sc(std::array::from_fn(|i| {
            ((self.0[i] as u32) >> (s.0[i] & 31)) as i32
        }))
    }
    #[inline(always)]
    unsafe fn transpose(a: [Self; 4]) -> [Self; 4] {
        std::array::from_fn(|j| Sc(std::array::from_fn(|i| a[i].0[j])))
    }
}

#[cfg(target_arch = "aarch64")]
pub(crate) use neon::Neon;

#[cfg(target_arch = "aarch64")]
// The method bodies are a single intrinsic call; the safety condition is in the trait documentation.
#[allow(unsafe_op_in_unsafe_fn)]
mod neon {
    use super::I32x4;
    use std::arch::aarch64::*;

    #[derive(Clone, Copy)]
    pub(crate) struct Neon(pub int32x4_t);

    impl I32x4 for Neon {
        #[inline(always)]
        unsafe fn splat(v: i32) -> Self {
            Neon(vdupq_n_s32(v))
        }
        #[inline(always)]
        unsafe fn load(p: *const i32) -> Self {
            Neon(unsafe { vld1q_s32(p) })
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut i32) {
            unsafe { vst1q_s32(p, self.0) }
        }
        #[inline(always)]
        unsafe fn add(self, b: Self) -> Self {
            Neon(vaddq_s32(self.0, b.0))
        }
        #[inline(always)]
        unsafe fn sub(self, b: Self) -> Self {
            Neon(vsubq_s32(self.0, b.0))
        }
        #[inline(always)]
        unsafe fn mul(self, b: Self) -> Self {
            Neon(vmulq_s32(self.0, b.0))
        }
        #[inline(always)]
        unsafe fn and(self, b: Self) -> Self {
            Neon(vandq_s32(self.0, b.0))
        }
        #[inline(always)]
        unsafe fn min(self, b: Self) -> Self {
            Neon(vminq_s32(self.0, b.0))
        }
        #[inline(always)]
        unsafe fn max(self, b: Self) -> Self {
            Neon(vmaxq_s32(self.0, b.0))
        }
        #[inline(always)]
        unsafe fn lt(self, b: Self) -> Self {
            Neon(vreinterpretq_s32_u32(vcltq_s32(self.0, b.0)))
        }
        #[inline(always)]
        unsafe fn shl<const N: i32>(self) -> Self {
            Neon(vshlq_n_s32::<N>(self.0))
        }
        #[inline(always)]
        unsafe fn sar<const N: i32>(self) -> Self {
            Neon(vshrq_n_s32::<N>(self.0))
        }
        #[inline(always)]
        unsafe fn shr_var(self, s: Self) -> Self {
            Neon(vreinterpretq_s32_u32(vshlq_u32(
                vreinterpretq_u32_s32(self.0),
                vnegq_s32(s.0),
            )))
        }
        #[inline(always)]
        unsafe fn transpose(a: [Self; 4]) -> [Self; 4] {
            let t0 = vtrn1q_s32(a[0].0, a[1].0);
            let t1 = vtrn2q_s32(a[0].0, a[1].0);
            let t2 = vtrn1q_s32(a[2].0, a[3].0);
            let t3 = vtrn2q_s32(a[2].0, a[3].0);
            let (u0, u1, u2, u3) = (
                vreinterpretq_s64_s32(t0),
                vreinterpretq_s64_s32(t1),
                vreinterpretq_s64_s32(t2),
                vreinterpretq_s64_s32(t3),
            );
            [
                Neon(vreinterpretq_s32_s64(vtrn1q_s64(u0, u2))),
                Neon(vreinterpretq_s32_s64(vtrn1q_s64(u1, u3))),
                Neon(vreinterpretq_s32_s64(vtrn2q_s64(u0, u2))),
                Neon(vreinterpretq_s32_s64(vtrn2q_s64(u1, u3))),
            ]
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) use sse::Sse41;

#[cfg(target_arch = "x86_64")]
mod sse {
    use super::I32x4;
    use std::arch::x86_64::*;

    /// SSE4.1: used only from inside `#[target_feature(enable = "sse4.1")]` functions (inlined).
    #[derive(Clone, Copy)]
    pub(crate) struct Sse41(pub __m128i);

    impl I32x4 for Sse41 {
        #[inline(always)]
        unsafe fn splat(v: i32) -> Self {
            Sse41(unsafe { _mm_set1_epi32(v) })
        }
        #[inline(always)]
        unsafe fn load(p: *const i32) -> Self {
            Sse41(unsafe { _mm_loadu_si128(p as *const __m128i) })
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut i32) {
            unsafe { _mm_storeu_si128(p as *mut __m128i, self.0) }
        }
        #[inline(always)]
        unsafe fn add(self, b: Self) -> Self {
            Sse41(unsafe { _mm_add_epi32(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn sub(self, b: Self) -> Self {
            Sse41(unsafe { _mm_sub_epi32(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn mul(self, b: Self) -> Self {
            Sse41(unsafe { _mm_mullo_epi32(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn and(self, b: Self) -> Self {
            Sse41(unsafe { _mm_and_si128(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn min(self, b: Self) -> Self {
            Sse41(unsafe { _mm_min_epi32(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn max(self, b: Self) -> Self {
            Sse41(unsafe { _mm_max_epi32(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn lt(self, b: Self) -> Self {
            Sse41(unsafe { _mm_cmplt_epi32(self.0, b.0) })
        }
        #[inline(always)]
        unsafe fn shl<const N: i32>(self) -> Self {
            Sse41(unsafe { _mm_slli_epi32::<N>(self.0) })
        }
        #[inline(always)]
        unsafe fn sar<const N: i32>(self) -> Self {
            Sse41(unsafe { _mm_srai_epi32::<N>(self.0) })
        }
        #[inline(always)]
        unsafe fn shr_var(self, s: Self) -> Self {
            unsafe {
                let (mut a, mut k) = ([0u32; 4], [0u32; 4]);
                _mm_storeu_si128(a.as_mut_ptr() as *mut __m128i, self.0);
                _mm_storeu_si128(k.as_mut_ptr() as *mut __m128i, s.0);
                let r: [u32; 4] = std::array::from_fn(|i| a[i] >> (k[i] & 31));
                Sse41(_mm_loadu_si128(r.as_ptr() as *const __m128i))
            }
        }
        #[inline(always)]
        unsafe fn transpose(a: [Self; 4]) -> [Self; 4] {
            unsafe {
                let t0 = _mm_unpacklo_epi32(a[0].0, a[1].0); // a0 b0 a1 b1
                let t1 = _mm_unpackhi_epi32(a[0].0, a[1].0); // a2 b2 a3 b3
                let t2 = _mm_unpacklo_epi32(a[2].0, a[3].0); // c0 d0 c1 d1
                let t3 = _mm_unpackhi_epi32(a[2].0, a[3].0); // c2 d2 c3 d3
                [
                    Sse41(_mm_unpacklo_epi64(t0, t2)),
                    Sse41(_mm_unpackhi_epi64(t0, t2)),
                    Sse41(_mm_unpacklo_epi64(t1, t3)),
                    Sse41(_mm_unpackhi_epi64(t1, t3)),
                ]
            }
        }
    }
}
