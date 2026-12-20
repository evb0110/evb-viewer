//! SIMD-accelerated and branchless PNG scanline unfiltering and row transforms.
//!
//! All routines avoid checked integer arithmetic overflow traps (the workspace
//! enables `overflow-checks = true` even in release builds) and per-pixel slice
//! bounds checks while maintaining 100% byte-exact parity with RFC 2083.
//!
//! Inner kernels accept Rust slice references (`&mut [u8]`, `&[u8]`) rather
//! than raw pointers so LLVM preserves `noalias` guarantees between the current
//! and previous scanlines.

use crate::RasterError;

/// Unfilters one PNG scanline in place using `previous` as the prior decoded
/// scanline (all zeros for the first row).
pub(crate) fn unfilter(
    row: &mut [u8],
    previous: &[u8],
    channels: usize,
    filter: u8,
) -> Result<(), RasterError> {
    assert_eq!(row.len(), previous.len());
    if filter > 4 {
        return Err(RasterError::invalid(format!(
            "Unsupported PNG filter: {filter}"
        )));
    }
    if row.is_empty() || filter == 0 || channels == 0 {
        return Ok(());
    }
    match filter {
        1 => unfilter_sub(row, channels),
        2 => unfilter_up(row, previous),
        3 => unfilter_average(row, previous, channels),
        4 => unfilter_paeth(row, previous, channels),
        _ => unreachable!(),
    }
    Ok(())
}

/// Computes PNG Filter Type 2 (Up) encoding: `dst[i] = cur[i].wrapping_sub(prev[i])`.
pub(crate) fn filter_up_row(dst: &mut [u8], cur: &[u8], prev: &[u8]) {
    assert_eq!(dst.len(), cur.len());
    assert_eq!(dst.len(), prev.len());
    if dst.is_empty() {
        return;
    }

    #[cfg(target_arch = "aarch64")]
    filter_up_row_neon(dst, cur, prev);

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support was verified at runtime.
            unsafe {
                filter_up_row_avx2(dst, cur, prev);
            }
        } else {
            filter_up_row_sse2(dst, cur, prev);
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    filter_up_row_wasm(dst, cur, prev);

    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    for ((d, &c), &p) in dst.iter_mut().zip(cur).zip(prev) {
        *d = c.wrapping_sub(p);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_load16(ptr: *const u8) -> core::arch::aarch64::uint8x16_t {
    core::ptr::read_unaligned(ptr.cast())
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_store16(ptr: *mut u8, v: core::arch::aarch64::uint8x16_t) {
    core::ptr::write_unaligned(ptr.cast(), v);
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
#[inline(always)]
unsafe fn neon_store8(ptr: *mut u8, v: core::arch::aarch64::uint8x8_t) {
    core::ptr::write_unaligned(ptr.cast(), v);
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn filter_up_row_neon(dst: &mut [u8], cur: &[u8], prev: &[u8]) {
    use core::arch::aarch64::*;
    let mut dst_chunks = dst.chunks_exact_mut(64);
    let mut cur_chunks = cur.chunks_exact(64);
    let mut prev_chunks = prev.chunks_exact(64);
    for ((d, c), p) in dst_chunks
        .by_ref()
        .zip(cur_chunks.by_ref())
        .zip(prev_chunks.by_ref())
    {
        // SAFETY: each chunk is exactly 64 bytes; NEON is baseline on aarch64.
        unsafe {
            let dp = d.as_mut_ptr();
            let cp = c.as_ptr();
            let pp = p.as_ptr();
            let c0 = neon_load16(cp);
            let p0 = neon_load16(pp);
            let c1 = neon_load16(cp.add(16));
            let p1 = neon_load16(pp.add(16));
            let c2 = neon_load16(cp.add(32));
            let p2 = neon_load16(pp.add(32));
            let c3 = neon_load16(cp.add(48));
            let p3 = neon_load16(pp.add(48));
            neon_store16(dp, vsubq_u8(c0, p0));
            neon_store16(dp.add(16), vsubq_u8(c1, p1));
            neon_store16(dp.add(32), vsubq_u8(c2, p2));
            neon_store16(dp.add(48), vsubq_u8(c3, p3));
        }
    }
    let mut dst_rem = dst_chunks.into_remainder().chunks_exact_mut(16);
    let mut cur_rem = cur_chunks.remainder().chunks_exact(16);
    let mut prev_rem = prev_chunks.remainder().chunks_exact(16);
    for ((d, c), p) in dst_rem
        .by_ref()
        .zip(cur_rem.by_ref())
        .zip(prev_rem.by_ref())
    {
        // SAFETY: each chunk is exactly 16 bytes.
        unsafe {
            neon_store16(
                d.as_mut_ptr(),
                vsubq_u8(neon_load16(c.as_ptr()), neon_load16(p.as_ptr())),
            );
        }
    }
    for ((d, &c), &p) in dst_rem
        .into_remainder()
        .iter_mut()
        .zip(cur_rem.remainder())
        .zip(prev_rem.remainder())
    {
        *d = c.wrapping_sub(p);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_up_row_avx2(dst: &mut [u8], cur: &[u8], prev: &[u8]) {
    use core::arch::x86_64::*;
    let mut dst_chunks = dst.chunks_exact_mut(64);
    let mut cur_chunks = cur.chunks_exact(64);
    let mut prev_chunks = prev.chunks_exact(64);
    for ((d, c), p) in dst_chunks
        .by_ref()
        .zip(cur_chunks.by_ref())
        .zip(prev_chunks.by_ref())
    {
        let dp = d.as_mut_ptr();
        let cp = c.as_ptr();
        let pp = p.as_ptr();
        let c0 = _mm256_loadu_si256(cp.cast());
        let p0 = _mm256_loadu_si256(pp.cast());
        let c1 = _mm256_loadu_si256(cp.add(32).cast());
        let p1 = _mm256_loadu_si256(pp.add(32).cast());
        _mm256_storeu_si256(dp.cast(), _mm256_sub_epi8(c0, p0));
        _mm256_storeu_si256(dp.add(32).cast(), _mm256_sub_epi8(c1, p1));
    }
    let mut dst_rem = dst_chunks.into_remainder().chunks_exact_mut(16);
    let mut cur_rem = cur_chunks.remainder().chunks_exact(16);
    let mut prev_rem = prev_chunks.remainder().chunks_exact(16);
    for ((d, c), p) in dst_rem
        .by_ref()
        .zip(cur_rem.by_ref())
        .zip(prev_rem.by_ref())
    {
        let cv = _mm_loadu_si128(c.as_ptr().cast());
        let pv = _mm_loadu_si128(p.as_ptr().cast());
        _mm_storeu_si128(d.as_mut_ptr().cast(), _mm_sub_epi8(cv, pv));
    }
    for ((d, &c), &p) in dst_rem
        .into_remainder()
        .iter_mut()
        .zip(cur_rem.remainder())
        .zip(prev_rem.remainder())
    {
        *d = c.wrapping_sub(p);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn filter_up_row_sse2(dst: &mut [u8], cur: &[u8], prev: &[u8]) {
    use core::arch::x86_64::*;
    let mut dst_chunks = dst.chunks_exact_mut(16);
    let mut cur_chunks = cur.chunks_exact(16);
    let mut prev_chunks = prev.chunks_exact(16);
    for ((d, c), p) in dst_chunks
        .by_ref()
        .zip(cur_chunks.by_ref())
        .zip(prev_chunks.by_ref())
    {
        // SAFETY: SSE2 is baseline on x86_64 and each chunk is 16 bytes.
        unsafe {
            let cv = _mm_loadu_si128(c.as_ptr().cast());
            let pv = _mm_loadu_si128(p.as_ptr().cast());
            _mm_storeu_si128(d.as_mut_ptr().cast(), _mm_sub_epi8(cv, pv));
        }
    }
    for ((d, &c), &p) in dst_chunks
        .into_remainder()
        .iter_mut()
        .zip(cur_chunks.remainder())
        .zip(prev_chunks.remainder())
    {
        *d = c.wrapping_sub(p);
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn filter_up_row_wasm(dst: &mut [u8], cur: &[u8], prev: &[u8]) {
    use core::arch::wasm32::*;
    let mut dst_chunks = dst.chunks_exact_mut(16);
    let mut cur_chunks = cur.chunks_exact(16);
    let mut prev_chunks = prev.chunks_exact(16);
    for ((d, c), p) in dst_chunks
        .by_ref()
        .zip(cur_chunks.by_ref())
        .zip(prev_chunks.by_ref())
    {
        // SAFETY: `simd128` is enabled and each chunk is 16 bytes.
        unsafe {
            let cv = v128_load(c.as_ptr().cast());
            let pv = v128_load(p.as_ptr().cast());
            v128_store(d.as_mut_ptr().cast(), u8x16_sub(cv, pv));
        }
    }
    for ((d, &c), &p) in dst_chunks
        .into_remainder()
        .iter_mut()
        .zip(cur_chunks.remainder())
        .zip(prev_chunks.remainder())
    {
        *d = c.wrapping_sub(p);
    }
}

// ---------------------------------------------------------------------------
// Filter Type 2: Up
// ---------------------------------------------------------------------------

#[inline]
fn unfilter_up(row: &mut [u8], previous: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    unfilter_up_neon(row, previous);

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support was verified at runtime.
            unsafe {
                unfilter_up_avx2(row, previous);
            }
        } else {
            unfilter_up_sse2(row, previous);
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unfilter_up_wasm(row, previous);

    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    for (target, &up) in row.iter_mut().zip(previous) {
        *target = target.wrapping_add(up);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn unfilter_up_neon(row: &mut [u8], previous: &[u8]) {
    use core::arch::aarch64::*;
    let mut row_chunks = row.chunks_exact_mut(64);
    let mut prev_chunks = previous.chunks_exact(64);
    for (r, p) in row_chunks.by_ref().zip(prev_chunks.by_ref()) {
        // SAFETY: each chunk is 64 bytes and NEON is baseline on aarch64.
        unsafe {
            let rp = r.as_mut_ptr();
            let pp = p.as_ptr();
            let r0 = neon_load16(rp);
            let p0 = neon_load16(pp);
            let r1 = neon_load16(rp.add(16));
            let p1 = neon_load16(pp.add(16));
            let r2 = neon_load16(rp.add(32));
            let p2 = neon_load16(pp.add(32));
            let r3 = neon_load16(rp.add(48));
            let p3 = neon_load16(pp.add(48));
            neon_store16(rp, vaddq_u8(r0, p0));
            neon_store16(rp.add(16), vaddq_u8(r1, p1));
            neon_store16(rp.add(32), vaddq_u8(r2, p2));
            neon_store16(rp.add(48), vaddq_u8(r3, p3));
        }
    }
    let mut row_rem = row_chunks.into_remainder().chunks_exact_mut(16);
    let mut prev_rem = prev_chunks.remainder().chunks_exact(16);
    for (r, p) in row_rem.by_ref().zip(prev_rem.by_ref()) {
        // SAFETY: each chunk is 16 bytes.
        unsafe {
            let rp = r.as_mut_ptr();
            neon_store16(rp, vaddq_u8(neon_load16(rp), neon_load16(p.as_ptr())));
        }
    }
    for (target, &up) in row_rem
        .into_remainder()
        .iter_mut()
        .zip(prev_rem.remainder())
    {
        *target = target.wrapping_add(up);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn unfilter_up_avx2(row: &mut [u8], previous: &[u8]) {
    use core::arch::x86_64::*;
    let mut row_chunks = row.chunks_exact_mut(64);
    let mut prev_chunks = previous.chunks_exact(64);
    for (r, p) in row_chunks.by_ref().zip(prev_chunks.by_ref()) {
        let rp = r.as_mut_ptr();
        let pp = p.as_ptr();
        let r0 = _mm256_loadu_si256(rp.cast());
        let p0 = _mm256_loadu_si256(pp.cast());
        let r1 = _mm256_loadu_si256(rp.add(32).cast());
        let p1 = _mm256_loadu_si256(pp.add(32).cast());
        _mm256_storeu_si256(rp.cast(), _mm256_add_epi8(r0, p0));
        _mm256_storeu_si256(rp.add(32).cast(), _mm256_add_epi8(r1, p1));
    }
    let mut row_rem = row_chunks.into_remainder().chunks_exact_mut(16);
    let mut prev_rem = prev_chunks.remainder().chunks_exact(16);
    for (r, p) in row_rem.by_ref().zip(prev_rem.by_ref()) {
        let rp = r.as_mut_ptr();
        let rv = _mm_loadu_si128(rp.cast());
        let pv = _mm_loadu_si128(p.as_ptr().cast());
        _mm_storeu_si128(rp.cast(), _mm_add_epi8(rv, pv));
    }
    for (target, &up) in row_rem
        .into_remainder()
        .iter_mut()
        .zip(prev_rem.remainder())
    {
        *target = target.wrapping_add(up);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn unfilter_up_sse2(row: &mut [u8], previous: &[u8]) {
    use core::arch::x86_64::*;
    let mut row_chunks = row.chunks_exact_mut(16);
    let mut prev_chunks = previous.chunks_exact(16);
    for (r, p) in row_chunks.by_ref().zip(prev_chunks.by_ref()) {
        // SAFETY: SSE2 is baseline on x86_64 and each chunk is 16 bytes.
        unsafe {
            let rp = r.as_mut_ptr();
            let rv = _mm_loadu_si128(rp.cast());
            let pv = _mm_loadu_si128(p.as_ptr().cast());
            _mm_storeu_si128(rp.cast(), _mm_add_epi8(rv, pv));
        }
    }
    for (target, &up) in row_chunks
        .into_remainder()
        .iter_mut()
        .zip(prev_chunks.remainder())
    {
        *target = target.wrapping_add(up);
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn unfilter_up_wasm(row: &mut [u8], previous: &[u8]) {
    use core::arch::wasm32::*;
    let mut row_chunks = row.chunks_exact_mut(16);
    let mut prev_chunks = previous.chunks_exact(16);
    for (r, p) in row_chunks.by_ref().zip(prev_chunks.by_ref()) {
        // SAFETY: `simd128` is enabled and each chunk is 16 bytes.
        unsafe {
            let rp = r.as_mut_ptr();
            let rv = v128_load(rp.cast());
            let pv = v128_load(p.as_ptr().cast());
            v128_store(rp.cast(), u8x16_add(rv, pv));
        }
    }
    for (target, &up) in row_chunks
        .into_remainder()
        .iter_mut()
        .zip(prev_chunks.remainder())
    {
        *target = target.wrapping_add(up);
    }
}

// ---------------------------------------------------------------------------
// Filter Type 1: Sub
// ---------------------------------------------------------------------------

#[inline]
fn unfilter_sub(row: &mut [u8], channels: usize) {
    if row.len() <= channels {
        return;
    }
    match channels {
        1 => unfilter_sub_1(row),
        2 => unfilter_sub_2(row),
        3 => unfilter_sub_3(row),
        4 => unfilter_sub_4(row),
        _ => unfilter_sub_generic(row, channels),
    }
}

#[inline]
fn unfilter_sub_1(row: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        use core::arch::aarch64::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: NEON is baseline on aarch64 and each chunk is 16 bytes.
        let mut acc = unsafe {
            let zero = vdupq_n_u8(0);
            let mut carry = zero;
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = neon_load16(ptr);
                v = vaddq_u8(v, vextq_u8(zero, v, 15));
                v = vaddq_u8(v, vextq_u8(zero, v, 14));
                v = vaddq_u8(v, vextq_u8(zero, v, 12));
                v = vaddq_u8(v, vextq_u8(zero, v, 8));
                v = vaddq_u8(v, carry);
                neon_store16(ptr, v);
                carry = vdupq_laneq_u8::<15>(v);
            }
            vgetq_lane_u8::<0>(carry)
        };
        for byte in chunks.into_remainder() {
            acc = acc.wrapping_add(*byte);
            *byte = acc;
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: SSE2 is baseline on x86_64 and each chunk is 16 bytes.
        let mut acc = unsafe {
            let mut carry = _mm_setzero_si128();
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = _mm_loadu_si128(ptr.cast());
                v = _mm_add_epi8(v, _mm_slli_si128::<1>(v));
                v = _mm_add_epi8(v, _mm_slli_si128::<2>(v));
                v = _mm_add_epi8(v, _mm_slli_si128::<4>(v));
                v = _mm_add_epi8(v, _mm_slli_si128::<8>(v));
                v = _mm_add_epi8(v, carry);
                _mm_storeu_si128(ptr.cast(), v);
                let hi = _mm_srli_si128::<15>(v);
                let b2 = _mm_unpacklo_epi8(hi, hi);
                let b4 = _mm_unpacklo_epi16(b2, b2);
                carry = _mm_shuffle_epi32::<0>(b4);
            }
            (_mm_cvtsi128_si32(carry) & 0xFF) as u8
        };
        for byte in chunks.into_remainder() {
            acc = acc.wrapping_add(*byte);
            *byte = acc;
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: `simd128` is enabled and each chunk is 16 bytes.
        let mut acc = unsafe {
            let zero = u8x16_splat(0);
            let mut carry = zero;
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = v128_load(ptr.cast());
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14>(v, zero),
                );
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13>(v, zero),
                );
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11>(v, zero),
                );
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 16, 16, 16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7>(
                        v, zero,
                    ),
                );
                v = u8x16_add(v, carry);
                v128_store(ptr.cast(), v);
                carry = i8x16_shuffle::<
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                    15,
                >(v, v);
            }
            u8x16_extract_lane::<0>(carry)
        };
        for byte in chunks.into_remainder() {
            acc = acc.wrapping_add(*byte);
            *byte = acc;
        }
    }

    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        let mut acc = 0u8;
        for byte in row {
            acc = acc.wrapping_add(*byte);
            *byte = acc;
        }
    }
}

#[inline]
fn unfilter_sub_2(row: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        use core::arch::aarch64::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: NEON is baseline on aarch64 and each chunk is 16 bytes.
        let (mut c0, mut c1) = unsafe {
            let zero = vdupq_n_u8(0);
            let mut carry = zero;
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = neon_load16(ptr);
                v = vaddq_u8(v, vextq_u8(zero, v, 14));
                v = vaddq_u8(v, vextq_u8(zero, v, 12));
                v = vaddq_u8(v, vextq_u8(zero, v, 8));
                v = vaddq_u8(v, carry);
                neon_store16(ptr, v);
                carry = vreinterpretq_u8_u16(vdupq_laneq_u16::<7>(vreinterpretq_u16_u8(v)));
            }
            (vgetq_lane_u8::<0>(carry), vgetq_lane_u8::<1>(carry))
        };
        let mut pairs = chunks.into_remainder().chunks_exact_mut(2);
        for p in pairs.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            p[0] = c0;
            p[1] = c1;
        }
        if let Some(last) = pairs.into_remainder().first_mut() {
            *last = c0.wrapping_add(*last);
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: SSE2 is baseline on x86_64 and each chunk is 16 bytes.
        let (mut c0, mut c1) = unsafe {
            let mut carry = _mm_setzero_si128();
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = _mm_loadu_si128(ptr.cast());
                v = _mm_add_epi8(v, _mm_slli_si128::<2>(v));
                v = _mm_add_epi8(v, _mm_slli_si128::<4>(v));
                v = _mm_add_epi8(v, _mm_slli_si128::<8>(v));
                v = _mm_add_epi8(v, carry);
                _mm_storeu_si128(ptr.cast(), v);
                let hi = _mm_srli_si128::<14>(v);
                let b4 = _mm_unpacklo_epi16(hi, hi);
                carry = _mm_shuffle_epi32::<0>(b4);
            }
            let word = _mm_cvtsi128_si32(carry) as u32;
            (word as u8, (word >> 8) as u8)
        };
        let mut pairs = chunks.into_remainder().chunks_exact_mut(2);
        for p in pairs.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            p[0] = c0;
            p[1] = c1;
        }
        if let Some(last) = pairs.into_remainder().first_mut() {
            *last = c0.wrapping_add(*last);
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: `simd128` is enabled and each chunk is 16 bytes.
        let (mut c0, mut c1) = unsafe {
            let zero = u8x16_splat(0);
            let mut carry = zero;
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = v128_load(ptr.cast());
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13>(v, zero),
                );
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11>(v, zero),
                );
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 16, 16, 16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7>(
                        v, zero,
                    ),
                );
                v = u8x16_add(v, carry);
                v128_store(ptr.cast(), v);
                carry = i8x16_shuffle::<
                    14,
                    15,
                    14,
                    15,
                    14,
                    15,
                    14,
                    15,
                    14,
                    15,
                    14,
                    15,
                    14,
                    15,
                    14,
                    15,
                >(v, v);
            }
            (
                u8x16_extract_lane::<0>(carry),
                u8x16_extract_lane::<1>(carry),
            )
        };
        let mut pairs = chunks.into_remainder().chunks_exact_mut(2);
        for p in pairs.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            p[0] = c0;
            p[1] = c1;
        }
        if let Some(last) = pairs.into_remainder().first_mut() {
            *last = c0.wrapping_add(*last);
        }
    }

    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        let mut c0 = 0u8;
        let mut c1 = 0u8;
        let mut pairs = row.chunks_exact_mut(2);
        for p in pairs.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            p[0] = c0;
            p[1] = c1;
        }
        if let Some(last) = pairs.into_remainder().first_mut() {
            *last = c0.wrapping_add(*last);
        }
    }
}

#[inline]
fn unfilter_sub_3(row: &mut [u8]) {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        use core::arch::aarch64::*;
        const BROADCAST_RGB3: [u8; 16] =
            [9, 10, 11, 9, 10, 11, 9, 10, 11, 9, 10, 11, 16, 16, 16, 16];
        let len = row.len();
        let row_ptr = row.as_mut_ptr();
        // SAFETY: `i + 16 <= len` guarantees 16-byte loads and 12-byte stores are in bounds.
        let (done, mut c0, mut c1, mut c2) = unsafe {
            let zero = vdupq_n_u8(0);
            let tbl = neon_load16(BROADCAST_RGB3.as_ptr());
            let mut carry = zero;
            let mut i = 0usize;
            while i + 16 <= len {
                let mut v = neon_load16(row_ptr.add(i));
                v = vaddq_u8(v, vextq_u8(zero, v, 13));
                v = vaddq_u8(v, vextq_u8(zero, v, 10));
                v = vaddq_u8(v, carry);
                neon_store8(row_ptr.add(i), vget_low_u8(v));
                let hi_u32 = vgetq_lane_u32::<2>(vreinterpretq_u32_u8(v));
                core::ptr::write_unaligned(row_ptr.add(i + 8).cast::<u32>(), hi_u32);
                carry = vqtbl1q_u8(v, tbl);
                i += 12;
            }
            (
                i,
                vgetq_lane_u8::<0>(carry),
                vgetq_lane_u8::<1>(carry),
                vgetq_lane_u8::<2>(carry),
            )
        };
        let mut triples = row[done..].chunks_exact_mut(3);
        for p in triples.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            c2 = c2.wrapping_add(p[2]);
            p[0] = c0;
            p[1] = c1;
            p[2] = c2;
        }
        let rem = triples.into_remainder();
        if !rem.is_empty() {
            rem[0] = c0.wrapping_add(rem[0]);
            if rem.len() > 1 {
                rem[1] = c1.wrapping_add(rem[1]);
            }
        }
    }

    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    {
        let mut c0 = 0u8;
        let mut c1 = 0u8;
        let mut c2 = 0u8;
        let mut triples = row.chunks_exact_mut(3);
        for p in triples.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            c2 = c2.wrapping_add(p[2]);
            p[0] = c0;
            p[1] = c1;
            p[2] = c2;
        }
        let rem = triples.into_remainder();
        if !rem.is_empty() {
            rem[0] = c0.wrapping_add(rem[0]);
            if rem.len() > 1 {
                rem[1] = c1.wrapping_add(rem[1]);
            }
        }
    }
}

#[inline]
fn unfilter_sub_4(row: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        use core::arch::aarch64::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: NEON is baseline on aarch64 and each chunk is 16 bytes.
        let (mut c0, mut c1, mut c2, mut c3) = unsafe {
            let zero = vdupq_n_u8(0);
            let mut carry = zero;
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = neon_load16(ptr);
                v = vaddq_u8(v, vextq_u8(zero, v, 12));
                v = vaddq_u8(v, vextq_u8(zero, v, 8));
                v = vaddq_u8(v, carry);
                neon_store16(ptr, v);
                carry = vreinterpretq_u8_u32(vdupq_laneq_u32::<3>(vreinterpretq_u32_u8(v)));
            }
            (
                vgetq_lane_u8::<0>(carry),
                vgetq_lane_u8::<1>(carry),
                vgetq_lane_u8::<2>(carry),
                vgetq_lane_u8::<3>(carry),
            )
        };
        let mut quads = chunks.into_remainder().chunks_exact_mut(4);
        for p in quads.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            c2 = c2.wrapping_add(p[2]);
            c3 = c3.wrapping_add(p[3]);
            p[0] = c0;
            p[1] = c1;
            p[2] = c2;
            p[3] = c3;
        }
        let rem = quads.into_remainder();
        let carry_arr = [c0, c1, c2];
        for (dst, &c) in rem.iter_mut().zip(&carry_arr) {
            *dst = dst.wrapping_add(c);
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: SSE2 is baseline on x86_64 and each chunk is 16 bytes.
        let (mut c0, mut c1, mut c2, mut c3) = unsafe {
            let mut carry = _mm_setzero_si128();
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = _mm_loadu_si128(ptr.cast());
                v = _mm_add_epi8(v, _mm_slli_si128::<4>(v));
                v = _mm_add_epi8(v, _mm_slli_si128::<8>(v));
                v = _mm_add_epi8(v, carry);
                _mm_storeu_si128(ptr.cast(), v);
                carry = _mm_shuffle_epi32::<0xFF>(v);
            }
            let word = _mm_cvtsi128_si32(carry) as u32;
            (
                word as u8,
                (word >> 8) as u8,
                (word >> 16) as u8,
                (word >> 24) as u8,
            )
        };
        let mut quads = chunks.into_remainder().chunks_exact_mut(4);
        for p in quads.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            c2 = c2.wrapping_add(p[2]);
            c3 = c3.wrapping_add(p[3]);
            p[0] = c0;
            p[1] = c1;
            p[2] = c2;
            p[3] = c3;
        }
        let rem = quads.into_remainder();
        let carry_arr = [c0, c1, c2];
        for (dst, &c) in rem.iter_mut().zip(&carry_arr) {
            *dst = dst.wrapping_add(c);
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let mut chunks = row.chunks_exact_mut(16);
        // SAFETY: `simd128` is enabled and each chunk is 16 bytes.
        let (mut c0, mut c1, mut c2, mut c3) = unsafe {
            let zero = u8x16_splat(0);
            let mut carry = zero;
            for chunk in chunks.by_ref() {
                let ptr = chunk.as_mut_ptr();
                let mut v = v128_load(ptr.cast());
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11>(v, zero),
                );
                v = u8x16_add(
                    v,
                    i8x16_shuffle::<16, 16, 16, 16, 16, 16, 16, 16, 0, 1, 2, 3, 4, 5, 6, 7>(
                        v, zero,
                    ),
                );
                v = u8x16_add(v, carry);
                v128_store(ptr.cast(), v);
                carry = i32x4_shuffle::<3, 3, 3, 3>(v, v);
            }
            (
                u8x16_extract_lane::<0>(carry),
                u8x16_extract_lane::<1>(carry),
                u8x16_extract_lane::<2>(carry),
                u8x16_extract_lane::<3>(carry),
            )
        };
        let mut quads = chunks.into_remainder().chunks_exact_mut(4);
        for p in quads.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            c2 = c2.wrapping_add(p[2]);
            c3 = c3.wrapping_add(p[3]);
            p[0] = c0;
            p[1] = c1;
            p[2] = c2;
            p[3] = c3;
        }
        let rem = quads.into_remainder();
        let carry_arr = [c0, c1, c2];
        for (dst, &c) in rem.iter_mut().zip(&carry_arr) {
            *dst = dst.wrapping_add(c);
        }
    }

    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        let mut c0 = 0u8;
        let mut c1 = 0u8;
        let mut c2 = 0u8;
        let mut c3 = 0u8;
        let mut quads = row.chunks_exact_mut(4);
        for p in quads.by_ref() {
            c0 = c0.wrapping_add(p[0]);
            c1 = c1.wrapping_add(p[1]);
            c2 = c2.wrapping_add(p[2]);
            c3 = c3.wrapping_add(p[3]);
            p[0] = c0;
            p[1] = c1;
            p[2] = c2;
            p[3] = c3;
        }
        let rem = quads.into_remainder();
        let carry_arr = [c0, c1, c2];
        for (dst, &c) in rem.iter_mut().zip(&carry_arr) {
            *dst = dst.wrapping_add(c);
        }
    }
}

#[inline]
fn unfilter_sub_generic(row: &mut [u8], channels: usize) {
    let len = row.len();
    let ptr = row.as_mut_ptr();
    // SAFETY: `channels <= i < len` so both `i` and `i - channels` are in bounds.
    unsafe {
        for i in channels..len {
            *ptr.add(i) = (*ptr.add(i)).wrapping_add(*ptr.add(i.wrapping_sub(channels)));
        }
    }
}

// ---------------------------------------------------------------------------
// Filter Type 3: Average
// ---------------------------------------------------------------------------

#[inline(always)]
fn avg_u8(a: u8, b: u8) -> u8 {
    (u32::from(a).wrapping_add(u32::from(b)) >> 1) as u8
}

#[inline]
fn unfilter_average(row: &mut [u8], previous: &[u8], channels: usize) {
    match channels {
        1 => unfilter_average_1(row, previous),
        2 => unfilter_average_2(row, previous),
        3 => unfilter_average_3(row, previous),
        4 => unfilter_average_4(row, previous),
        _ => unfilter_average_generic(row, previous, channels),
    }
}

#[inline]
fn unfilter_average_1(row: &mut [u8], previous: &[u8]) {
    let mut a = 0u8;
    for (r, &b) in row.iter_mut().zip(previous) {
        a = r.wrapping_add(avg_u8(a, b));
        *r = a;
    }
}

#[inline]
fn unfilter_average_2(row: &mut [u8], previous: &[u8]) {
    let mut a0 = 0u8;
    let mut a1 = 0u8;
    let mut rc = row.chunks_exact_mut(2);
    let mut pc = previous.chunks_exact(2);
    for (r, p) in rc.by_ref().zip(pc.by_ref()) {
        a0 = r[0].wrapping_add(avg_u8(a0, p[0]));
        a1 = r[1].wrapping_add(avg_u8(a1, p[1]));
        r[0] = a0;
        r[1] = a1;
    }
    if let (Some(r), Some(&p)) = (rc.into_remainder().first_mut(), pc.remainder().first()) {
        *r = r.wrapping_add(avg_u8(a0, p));
    }
}

#[inline]
fn unfilter_average_3(row: &mut [u8], previous: &[u8]) {
    let mut a0 = 0u8;
    let mut a1 = 0u8;
    let mut a2 = 0u8;
    let mut rc = row.chunks_exact_mut(3);
    let mut pc = previous.chunks_exact(3);
    for (r, p) in rc.by_ref().zip(pc.by_ref()) {
        a0 = r[0].wrapping_add(avg_u8(a0, p[0]));
        a1 = r[1].wrapping_add(avg_u8(a1, p[1]));
        a2 = r[2].wrapping_add(avg_u8(a2, p[2]));
        r[0] = a0;
        r[1] = a1;
        r[2] = a2;
    }
    let carry = [a0, a1];
    for ((r, &p), &a) in rc
        .into_remainder()
        .iter_mut()
        .zip(pc.remainder())
        .zip(&carry)
    {
        *r = r.wrapping_add(avg_u8(a, p));
    }
}

#[inline]
fn unfilter_average_4(row: &mut [u8], previous: &[u8]) {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        use core::arch::aarch64::*;
        let mut rc16 = row.chunks_exact_mut(16);
        let mut pc16 = previous.chunks_exact(16);
        // SAFETY: NEON is baseline on aarch64 and each chunk is 16 bytes.
        let mut a = unsafe {
            let mut a = vdup_n_u8(0);
            for (r16, p16) in rc16.by_ref().zip(pc16.by_ref()) {
                let prev16 = neon_load16(p16.as_ptr());
                let raw16 = neon_load16(r16.as_ptr());

                let b0 = vget_low_u8(prev16);
                let r0 = vget_low_u8(raw16);
                a = vadd_u8(r0, vhadd_u8(a, b0));
                let out0 = a;

                let b1 = vext_u8::<4>(b0, b0);
                let r1 = vext_u8::<4>(r0, r0);
                a = vadd_u8(r1, vhadd_u8(a, b1));
                let out_lo = vreinterpret_u8_u32(vzip1_u32(
                    vreinterpret_u32_u8(out0),
                    vreinterpret_u32_u8(a),
                ));

                let b2 = vget_high_u8(prev16);
                let r2 = vget_high_u8(raw16);
                a = vadd_u8(r2, vhadd_u8(a, b2));
                let out2 = a;

                let b3 = vext_u8::<4>(b2, b2);
                let r3 = vext_u8::<4>(r2, r2);
                a = vadd_u8(r3, vhadd_u8(a, b3));
                let out_hi = vreinterpret_u8_u32(vzip1_u32(
                    vreinterpret_u32_u8(out2),
                    vreinterpret_u32_u8(a),
                ));

                neon_store16(r16.as_mut_ptr(), vcombine_u8(out_lo, out_hi));
            }
            a
        };
        let mut rc4 = rc16.into_remainder().chunks_exact_mut(4);
        let mut pc4 = pc16.remainder().chunks_exact(4);
        for (r, p) in rc4.by_ref().zip(pc4.by_ref()) {
            // SAFETY: each chunk is 4 bytes.
            unsafe {
                let b = vreinterpret_u8_u32(vdup_n_u32(core::ptr::read_unaligned(
                    p.as_ptr().cast::<u32>(),
                )));
                let rv = vreinterpret_u8_u32(vdup_n_u32(core::ptr::read_unaligned(
                    r.as_ptr().cast::<u32>(),
                )));
                a = vadd_u8(rv, vhadd_u8(a, b));
                core::ptr::write_unaligned(
                    r.as_mut_ptr().cast::<u32>(),
                    vget_lane_u32::<0>(vreinterpret_u32_u8(a)),
                );
            }
        }
        // SAFETY: lane indices 0..3 are valid for `uint8x8_t`.
        let carry = unsafe {
            [
                vget_lane_u8::<0>(a),
                vget_lane_u8::<1>(a),
                vget_lane_u8::<2>(a),
            ]
        };
        for ((r, &p), &av) in rc4
            .into_remainder()
            .iter_mut()
            .zip(pc4.remainder())
            .zip(&carry)
        {
            *r = r.wrapping_add(avg_u8(av, p));
        }
    }

    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    {
        let mut a0 = 0u8;
        let mut a1 = 0u8;
        let mut a2 = 0u8;
        let mut a3 = 0u8;
        let mut rc = row.chunks_exact_mut(4);
        let mut pc = previous.chunks_exact(4);
        for (r, p) in rc.by_ref().zip(pc.by_ref()) {
            a0 = r[0].wrapping_add(avg_u8(a0, p[0]));
            a1 = r[1].wrapping_add(avg_u8(a1, p[1]));
            a2 = r[2].wrapping_add(avg_u8(a2, p[2]));
            a3 = r[3].wrapping_add(avg_u8(a3, p[3]));
            r[0] = a0;
            r[1] = a1;
            r[2] = a2;
            r[3] = a3;
        }
        let carry = [a0, a1, a2];
        for ((r, &p), &a) in rc
            .into_remainder()
            .iter_mut()
            .zip(pc.remainder())
            .zip(&carry)
        {
            *r = r.wrapping_add(avg_u8(a, p));
        }
    }
}

#[inline]
fn unfilter_average_generic(row: &mut [u8], previous: &[u8], channels: usize) {
    let len = row.len();
    let prefix = channels.min(len);
    for (r, &p) in row[..prefix].iter_mut().zip(&previous[..prefix]) {
        *r = r.wrapping_add(p >> 1);
    }
    let row_ptr = row.as_mut_ptr();
    let prev_ptr = previous.as_ptr();
    // SAFETY: `prefix <= i < len` and `row.len() == previous.len() == len`.
    unsafe {
        for i in prefix..len {
            let left = *row_ptr.add(i.wrapping_sub(channels));
            *row_ptr.add(i) = (*row_ptr.add(i)).wrapping_add(avg_u8(left, *prev_ptr.add(i)));
        }
    }
}

// ---------------------------------------------------------------------------
// Filter Type 4: Paeth
// ---------------------------------------------------------------------------

/// Branchless, overflow-check-free scalar Paeth predictor (RFC 2083).
#[inline(always)]
pub(crate) fn paeth_scalar(left: u8, up: u8, upper_left: u8) -> u8 {
    let a = i32::from(left);
    let b = i32::from(up);
    let c = i32::from(upper_left);
    let pa = b.wrapping_sub(c).unsigned_abs();
    let pb = a.wrapping_sub(c).unsigned_abs();
    let pc = a
        .wrapping_add(b)
        .wrapping_sub(c.wrapping_add(c))
        .unsigned_abs();
    let mut best_dist = pa;
    let mut best_val = a;
    if pb < best_dist {
        best_dist = pb;
        best_val = b;
    }
    if pc < best_dist {
        best_val = c;
    }
    best_val as u8
}

/// Computes `raw.wrapping_add(paeth(a, b, c))` as an `i32` in `0..=255`,
/// hoisting `pa`, `t = b - 2*c`, `rb`, and `rc` off the loop-carried `a` path.
#[inline(always)]
fn paeth_step_i32(raw: i32, a: i32, b: i32, c: i32) -> i32 {
    let pa = b.wrapping_sub(c).unsigned_abs();
    let t = b.wrapping_sub(c.wrapping_add(c));
    let rb = raw.wrapping_add(b) & 0xFF;
    let rc = raw.wrapping_add(c) & 0xFF;

    let pb = a.wrapping_sub(c).unsigned_abs();
    let pc = a.wrapping_add(t).unsigned_abs();
    let ra = raw.wrapping_add(a) & 0xFF;

    let mut best_dist = pa;
    let mut best_val = ra;
    if pb < best_dist {
        best_dist = pb;
        best_val = rb;
    }
    if pc < best_dist {
        best_val = rc;
    }
    best_val
}

#[inline]
fn unfilter_paeth(row: &mut [u8], previous: &[u8], channels: usize) {
    match channels {
        1 => unfilter_paeth_1(row, previous),
        2 => unfilter_paeth_2(row, previous),
        3 => unfilter_paeth_3(row, previous),
        4 => unfilter_paeth_4(row, previous),
        _ => unfilter_paeth_generic(row, previous, channels),
    }
}

#[inline]
fn unfilter_paeth_1(row: &mut [u8], previous: &[u8]) {
    let mut a = 0i32;
    let mut c = 0i32;
    for (r_slot, &b_u8) in row.iter_mut().zip(previous) {
        let b = i32::from(b_u8);
        let r = i32::from(*r_slot);
        a = paeth_step_i32(r, a, b, c);
        *r_slot = a as u8;
        c = b;
    }
}

#[inline]
fn unfilter_paeth_2(row: &mut [u8], previous: &[u8]) {
    let mut a0 = 0i32;
    let mut a1 = 0i32;
    let mut c0 = 0i32;
    let mut c1 = 0i32;
    let mut rc = row.chunks_exact_mut(2);
    let mut pc = previous.chunks_exact(2);
    for (r, p) in rc.by_ref().zip(pc.by_ref()) {
        let b0 = i32::from(p[0]);
        let b1 = i32::from(p[1]);
        a0 = paeth_step_i32(i32::from(r[0]), a0, b0, c0);
        a1 = paeth_step_i32(i32::from(r[1]), a1, b1, c1);
        r[0] = a0 as u8;
        r[1] = a1 as u8;
        c0 = b0;
        c1 = b1;
    }
    if let (Some(r), Some(&p)) = (rc.into_remainder().first_mut(), pc.remainder().first()) {
        *r = paeth_step_i32(i32::from(*r), a0, i32::from(p), c0) as u8;
    }
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
#[inline(always)]
unsafe fn neon_paeth_step_i16(
    r: core::arch::aarch64::int16x4_t,
    a: core::arch::aarch64::int16x4_t,
    b: core::arch::aarch64::int16x4_t,
    c: core::arch::aarch64::int16x4_t,
    mask_ff: core::arch::aarch64::int16x4_t,
) -> core::arch::aarch64::int16x4_t {
    use core::arch::aarch64::*;
    // Independent of loop-carried `a`:
    let pa = vabd_s16(b, c);
    let t = vsub_s16(vadd_s16(c, c), b);
    let rb = vand_s16(vadd_s16(r, b), mask_ff);
    let rc = vand_s16(vadd_s16(r, c), mask_ff);

    // Dependent on `a`: `|p - c| = |a + b - 2*c| = |a - (2*c - b)| = |a - t|`.
    let pb = vabd_s16(a, c);
    let pc = vabd_s16(a, t);
    let ra = vand_s16(vadd_s16(r, a), mask_ff);

    let mask_b = vclt_s16(pb, pa);
    let lt_ca = vclt_s16(pc, pa);
    let lt_cb = vclt_s16(pc, pb);
    let mask_c = vand_u16(lt_ca, lt_cb);
    let val_ab = vbsl_s16(mask_b, rb, ra);
    vbsl_s16(mask_c, rc, val_ab)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn sse2_load4_i16(
    ptr: *const u8,
    zero: core::arch::x86_64::__m128i,
) -> core::arch::x86_64::__m128i {
    use core::arch::x86_64::*;
    let word = core::ptr::read_unaligned(ptr.cast::<i32>());
    _mm_unpacklo_epi8(_mm_cvtsi32_si128(word), zero)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn sse2_pack4_i16(v: core::arch::x86_64::__m128i) -> u32 {
    use core::arch::x86_64::*;
    _mm_cvtsi128_si32(_mm_packus_epi16(v, v)) as u32
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn sse2_paeth_step_i16(
    r: core::arch::x86_64::__m128i,
    a: core::arch::x86_64::__m128i,
    b: core::arch::x86_64::__m128i,
    c: core::arch::x86_64::__m128i,
    zero: core::arch::x86_64::__m128i,
    mask_ff: core::arch::x86_64::__m128i,
) -> core::arch::x86_64::__m128i {
    use core::arch::x86_64::*;
    #[inline(always)]
    unsafe fn abs16(x: __m128i, zero: __m128i) -> __m128i {
        _mm_max_epi16(x, _mm_sub_epi16(zero, x))
    }
    let pa = abs16(_mm_sub_epi16(b, c), zero);
    let t = _mm_sub_epi16(b, _mm_add_epi16(c, c));
    let rb = _mm_and_si128(_mm_add_epi16(r, b), mask_ff);
    let rc = _mm_and_si128(_mm_add_epi16(r, c), mask_ff);

    let pb = abs16(_mm_sub_epi16(a, c), zero);
    let pc = abs16(_mm_add_epi16(a, t), zero);
    let ra = _mm_and_si128(_mm_add_epi16(r, a), mask_ff);

    let mask_b = _mm_cmplt_epi16(pb, pa);
    let min_ab = _mm_min_epi16(pa, pb);
    let val_ab = _mm_or_si128(_mm_and_si128(mask_b, rb), _mm_andnot_si128(mask_b, ra));
    let mask_c = _mm_cmplt_epi16(pc, min_ab);
    _mm_or_si128(_mm_and_si128(mask_c, rc), _mm_andnot_si128(mask_c, val_ab))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
unsafe fn wasm_load4_i16(ptr: *const u8) -> core::arch::wasm32::v128 {
    use core::arch::wasm32::*;
    let word = core::ptr::read_unaligned(ptr.cast::<u32>());
    u16x8_extend_low_u8x16(u32x4_splat(word))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
unsafe fn wasm_pack4_i16(v: core::arch::wasm32::v128) -> u32 {
    use core::arch::wasm32::*;
    u32x4_extract_lane::<0>(u8x16_narrow_i16x8(v, v))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
unsafe fn wasm_paeth_step_i16(
    r: core::arch::wasm32::v128,
    a: core::arch::wasm32::v128,
    b: core::arch::wasm32::v128,
    c: core::arch::wasm32::v128,
    mask_ff: core::arch::wasm32::v128,
) -> core::arch::wasm32::v128 {
    use core::arch::wasm32::*;
    let pa = i16x8_abs(i16x8_sub(b, c));
    let t = i16x8_sub(b, i16x8_add(c, c));
    let rb = v128_and(i16x8_add(r, b), mask_ff);
    let rc = v128_and(i16x8_add(r, c), mask_ff);

    let pb = i16x8_abs(i16x8_sub(a, c));
    let pc = i16x8_abs(i16x8_add(a, t));
    let ra = v128_and(i16x8_add(r, a), mask_ff);

    let mask_b = i16x8_lt(pb, pa);
    let min_ab = i16x8_min(pa, pb);
    let val_ab = v128_bitselect(rb, ra, mask_b);
    let mask_c = i16x8_lt(pc, min_ab);
    v128_bitselect(rc, val_ab, mask_c)
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
unsafe fn store3_le(ptr: *mut u8, word: u32) {
    core::ptr::write_unaligned(ptr.cast::<u16>(), word as u16);
    *ptr.add(2) = (word >> 16) as u8;
}

#[inline]
fn unfilter_paeth_3(row: &mut [u8], previous: &[u8]) {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        use core::arch::aarch64::*;
        const UNPACK_RGB: [u8; 16] = [0, 1, 2, 0, 3, 4, 5, 0, 6, 7, 8, 0, 9, 10, 11, 0];
        const PACK_RGB: [u8; 16] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 0, 0, 0, 0];
        let len = row.len();
        let row_ptr = row.as_mut_ptr();
        let prev_ptr = previous.as_ptr();
        // Process 4 RGB pixels (12 bytes) per iteration keeping `a` and `c` in
        // `int16x4_t` so the loop-carried dependency avoids widen/narrow stalls.
        // SAFETY: `i + 16 <= len` guarantees 16-byte reads and 12-byte stores are in bounds.
        let (done, mut a0, mut a1, mut a2, mut c0, mut c1, mut c2) = unsafe {
            let unpack_tbl = vld1q_u8(UNPACK_RGB.as_ptr());
            let pack_tbl = vld1q_u8(PACK_RGB.as_ptr());
            let mask_ff = vdup_n_s16(0x00FF);
            let mut a = vdup_n_s16(0);
            let mut c = vdup_n_s16(0);
            let mut i = 0usize;
            while i + 16 <= len {
                let prev_u = vqtbl1q_u8(neon_load16(prev_ptr.add(i)), unpack_tbl);
                let raw_u = vqtbl1q_u8(neon_load16(row_ptr.add(i)), unpack_tbl);

                let prev_lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(prev_u)));
                let prev_hi = vreinterpretq_s16_u16(vmovl_high_u8(prev_u));
                let raw_lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(raw_u)));
                let raw_hi = vreinterpretq_s16_u16(vmovl_high_u8(raw_u));

                let b0 = vget_low_s16(prev_lo);
                let r0 = vget_low_s16(raw_lo);
                a = neon_paeth_step_i16(r0, a, b0, c, mask_ff);
                let out0 = a;
                c = b0;

                let b1 = vget_high_s16(prev_lo);
                let r1 = vget_high_s16(raw_lo);
                a = neon_paeth_step_i16(r1, a, b1, c, mask_ff);
                let out1 = a;
                c = b1;

                let b2 = vget_low_s16(prev_hi);
                let r2 = vget_low_s16(raw_hi);
                a = neon_paeth_step_i16(r2, a, b2, c, mask_ff);
                let out2 = a;
                c = b2;

                let b3 = vget_high_s16(prev_hi);
                let r3 = vget_high_s16(raw_hi);
                a = neon_paeth_step_i16(r3, a, b3, c, mask_ff);
                let out3 = a;
                c = b3;

                let p01 = vmovn_u16(vreinterpretq_u16_s16(vcombine_s16(out0, out1)));
                let p23 = vmovn_u16(vreinterpretq_u16_s16(vcombine_s16(out2, out3)));
                let packed = vqtbl1q_u8(vcombine_u8(p01, p23), pack_tbl);
                neon_store8(row_ptr.add(i), vget_low_u8(packed));
                core::ptr::write_unaligned(
                    row_ptr.add(i + 8).cast::<u32>(),
                    vgetq_lane_u32::<2>(vreinterpretq_u32_u8(packed)),
                );
                i += 12;
            }
            (
                i,
                i32::from(vget_lane_s16::<0>(a)),
                i32::from(vget_lane_s16::<1>(a)),
                i32::from(vget_lane_s16::<2>(a)),
                i32::from(vget_lane_s16::<0>(c)),
                i32::from(vget_lane_s16::<1>(c)),
                i32::from(vget_lane_s16::<2>(c)),
            )
        };
        let mut rc = row[done..].chunks_exact_mut(3);
        let mut pc = previous[done..].chunks_exact(3);
        for (r, p) in rc.by_ref().zip(pc.by_ref()) {
            let b0 = i32::from(p[0]);
            let b1 = i32::from(p[1]);
            let b2 = i32::from(p[2]);
            a0 = paeth_step_i32(i32::from(r[0]), a0, b0, c0);
            a1 = paeth_step_i32(i32::from(r[1]), a1, b1, c1);
            a2 = paeth_step_i32(i32::from(r[2]), a2, b2, c2);
            r[0] = a0 as u8;
            r[1] = a1 as u8;
            r[2] = a2 as u8;
            c0 = b0;
            c1 = b1;
            c2 = b2;
        }
        let rem_r = rc.into_remainder();
        let rem_p = pc.remainder();
        if !rem_r.is_empty() {
            rem_r[0] = paeth_step_i32(i32::from(rem_r[0]), a0, i32::from(rem_p[0]), c0) as u8;
            if rem_r.len() > 1 {
                rem_r[1] = paeth_step_i32(i32::from(rem_r[1]), a1, i32::from(rem_p[1]), c1) as u8;
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let len = row.len();
        if len < 4 {
            for (r, &p) in row.iter_mut().zip(previous) {
                *r = r.wrapping_add(p);
            }
            return;
        }
        let row_ptr = row.as_mut_ptr();
        let prev_ptr = previous.as_ptr();
        // SAFETY: SSE2 is baseline on x86_64 and `i + 4 <= len` bounds every 4-byte load.
        unsafe {
            let zero = _mm_setzero_si128();
            let mask_ff = _mm_set1_epi16(0x00FF);
            let mut c = sse2_load4_i16(prev_ptr, zero);
            let r0 = sse2_load4_i16(row_ptr, zero);
            let mut a = _mm_and_si128(_mm_add_epi16(r0, c), mask_ff);
            store3_le(row_ptr, sse2_pack4_i16(a));

            let mut i = 3usize;
            while i + 4 <= len {
                let b = sse2_load4_i16(prev_ptr.add(i), zero);
                let r = sse2_load4_i16(row_ptr.add(i), zero);
                a = sse2_paeth_step_i16(r, a, b, c, zero, mask_ff);
                store3_le(row_ptr.add(i), sse2_pack4_i16(a));
                c = b;
                i += 3;
            }
            while i < len {
                let left = *row_ptr.add(i - 3);
                let up = *prev_ptr.add(i);
                let ul = *prev_ptr.add(i - 3);
                *row_ptr.add(i) = (*row_ptr.add(i)).wrapping_add(paeth_scalar(left, up, ul));
                i += 1;
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let len = row.len();
        if len < 4 {
            for (r, &p) in row.iter_mut().zip(previous) {
                *r = r.wrapping_add(p);
            }
            return;
        }
        let row_ptr = row.as_mut_ptr();
        let prev_ptr = previous.as_ptr();
        // SAFETY: `simd128` is enabled and `i + 4 <= len` bounds every 4-byte load.
        unsafe {
            let mask_ff = i16x8_splat(0x00FF);
            let mut c = wasm_load4_i16(prev_ptr);
            let r0 = wasm_load4_i16(row_ptr);
            let mut a = v128_and(i16x8_add(r0, c), mask_ff);
            store3_le(row_ptr, wasm_pack4_i16(a));

            let mut i = 3usize;
            while i + 4 <= len {
                let b = wasm_load4_i16(prev_ptr.add(i));
                let r = wasm_load4_i16(row_ptr.add(i));
                a = wasm_paeth_step_i16(r, a, b, c, mask_ff);
                store3_le(row_ptr.add(i), wasm_pack4_i16(a));
                c = b;
                i += 3;
            }
            while i < len {
                let left = *row_ptr.add(i - 3);
                let up = *prev_ptr.add(i);
                let ul = *prev_ptr.add(i - 3);
                *row_ptr.add(i) = (*row_ptr.add(i)).wrapping_add(paeth_scalar(left, up, ul));
                i += 1;
            }
        }
    }

    #[cfg(not(any(
        all(target_arch = "aarch64", target_endian = "little"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        let mut a0 = 0i32;
        let mut a1 = 0i32;
        let mut a2 = 0i32;
        let mut c0 = 0i32;
        let mut c1 = 0i32;
        let mut c2 = 0i32;
        let mut rc = row.chunks_exact_mut(3);
        let mut pc = previous.chunks_exact(3);
        for (r, p) in rc.by_ref().zip(pc.by_ref()) {
            let b0 = i32::from(p[0]);
            let b1 = i32::from(p[1]);
            let b2 = i32::from(p[2]);
            a0 = paeth_step_i32(i32::from(r[0]), a0, b0, c0);
            a1 = paeth_step_i32(i32::from(r[1]), a1, b1, c1);
            a2 = paeth_step_i32(i32::from(r[2]), a2, b2, c2);
            r[0] = a0 as u8;
            r[1] = a1 as u8;
            r[2] = a2 as u8;
            c0 = b0;
            c1 = b1;
            c2 = b2;
        }
        let rem_r = rc.into_remainder();
        let rem_p = pc.remainder();
        if !rem_r.is_empty() {
            rem_r[0] = paeth_step_i32(i32::from(rem_r[0]), a0, i32::from(rem_p[0]), c0) as u8;
            if rem_r.len() > 1 {
                rem_r[1] = paeth_step_i32(i32::from(rem_r[1]), a1, i32::from(rem_p[1]), c1) as u8;
            }
        }
    }
}

#[inline]
fn unfilter_paeth_4(row: &mut [u8], previous: &[u8]) {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        use core::arch::aarch64::*;
        let mut rc16 = row.chunks_exact_mut(16);
        let mut pc16 = previous.chunks_exact(16);
        // SAFETY: NEON is baseline on aarch64 and each chunk is 16 bytes.
        let (mut a, mut c, mask_ff) = unsafe {
            let mask_ff = vdup_n_s16(0x00FF);
            let mut a = vdup_n_s16(0);
            let mut c = vdup_n_s16(0);
            for (r16, p16) in rc16.by_ref().zip(pc16.by_ref()) {
                let prev16 = neon_load16(p16.as_ptr());
                let raw16 = neon_load16(r16.as_ptr());

                let prev_lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(prev16)));
                let prev_hi = vreinterpretq_s16_u16(vmovl_high_u8(prev16));
                let raw_lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(raw16)));
                let raw_hi = vreinterpretq_s16_u16(vmovl_high_u8(raw16));

                let b0 = vget_low_s16(prev_lo);
                let r0 = vget_low_s16(raw_lo);
                a = neon_paeth_step_i16(r0, a, b0, c, mask_ff);
                let out0 = a;
                c = b0;

                let b1 = vget_high_s16(prev_lo);
                let r1 = vget_high_s16(raw_lo);
                a = neon_paeth_step_i16(r1, a, b1, c, mask_ff);
                let out1 = a;
                c = b1;

                let b2 = vget_low_s16(prev_hi);
                let r2 = vget_low_s16(raw_hi);
                a = neon_paeth_step_i16(r2, a, b2, c, mask_ff);
                let out2 = a;
                c = b2;

                let b3 = vget_high_s16(prev_hi);
                let r3 = vget_high_s16(raw_hi);
                a = neon_paeth_step_i16(r3, a, b3, c, mask_ff);
                let out3 = a;
                c = b3;

                let out_lo = vmovn_u16(vreinterpretq_u16_s16(vcombine_s16(out0, out1)));
                let out_hi = vmovn_u16(vreinterpretq_u16_s16(vcombine_s16(out2, out3)));
                neon_store16(r16.as_mut_ptr(), vcombine_u8(out_lo, out_hi));
            }
            (a, c, mask_ff)
        };
        let mut rc4 = rc16.into_remainder().chunks_exact_mut(4);
        let mut pc4 = pc16.remainder().chunks_exact(4);
        for (r, p) in rc4.by_ref().zip(pc4.by_ref()) {
            // SAFETY: each chunk is 4 bytes.
            unsafe {
                let b_u8 = vreinterpret_u8_u32(vdup_n_u32(core::ptr::read_unaligned(
                    p.as_ptr().cast::<u32>(),
                )));
                let r_u8 = vreinterpret_u8_u32(vdup_n_u32(core::ptr::read_unaligned(
                    r.as_ptr().cast::<u32>(),
                )));
                let b = vget_low_s16(vreinterpretq_s16_u16(vmovl_u8(b_u8)));
                let rv = vget_low_s16(vreinterpretq_s16_u16(vmovl_u8(r_u8)));
                a = neon_paeth_step_i16(rv, a, b, c, mask_ff);
                let packed = vmovn_u16(vreinterpretq_u16_s16(vcombine_s16(a, a)));
                core::ptr::write_unaligned(
                    r.as_mut_ptr().cast::<u32>(),
                    vget_lane_u32::<0>(vreinterpret_u32_u8(packed)),
                );
                c = b;
            }
        }
        // SAFETY: lane indices 0..3 are valid for `int16x4_t`.
        let (a_arr, c_arr) = unsafe {
            (
                [
                    vget_lane_s16::<0>(a) as u8,
                    vget_lane_s16::<1>(a) as u8,
                    vget_lane_s16::<2>(a) as u8,
                ],
                [
                    vget_lane_s16::<0>(c) as u8,
                    vget_lane_s16::<1>(c) as u8,
                    vget_lane_s16::<2>(c) as u8,
                ],
            )
        };
        for (((r, &p), &av), &cv) in rc4
            .into_remainder()
            .iter_mut()
            .zip(pc4.remainder())
            .zip(&a_arr)
            .zip(&c_arr)
        {
            *r = r.wrapping_add(paeth_scalar(av, p, cv));
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::*;
        let mut rc4 = row.chunks_exact_mut(4);
        let mut pc4 = previous.chunks_exact(4);
        // SAFETY: SSE2 is baseline on x86_64 and each chunk is 4 bytes.
        let (a_word, c_word) = unsafe {
            let zero = _mm_setzero_si128();
            let mask_ff = _mm_set1_epi16(0x00FF);
            let mut a = zero;
            let mut c = zero;
            for (r, p) in rc4.by_ref().zip(pc4.by_ref()) {
                let b = sse2_load4_i16(p.as_ptr(), zero);
                let rv = sse2_load4_i16(r.as_ptr(), zero);
                a = sse2_paeth_step_i16(rv, a, b, c, zero, mask_ff);
                core::ptr::write_unaligned(r.as_mut_ptr().cast::<u32>(), sse2_pack4_i16(a));
                c = b;
            }
            (sse2_pack4_i16(a), sse2_pack4_i16(c))
        };
        let a_arr = [a_word as u8, (a_word >> 8) as u8, (a_word >> 16) as u8];
        let c_arr = [c_word as u8, (c_word >> 8) as u8, (c_word >> 16) as u8];
        for (((r, &p), &av), &cv) in rc4
            .into_remainder()
            .iter_mut()
            .zip(pc4.remainder())
            .zip(&a_arr)
            .zip(&c_arr)
        {
            *r = r.wrapping_add(paeth_scalar(av, p, cv));
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let mut rc4 = row.chunks_exact_mut(4);
        let mut pc4 = previous.chunks_exact(4);
        // SAFETY: `simd128` is enabled and each chunk is 4 bytes.
        let (a_word, c_word) = unsafe {
            let mask_ff = i16x8_splat(0x00FF);
            let mut a = i16x8_splat(0);
            let mut c = i16x8_splat(0);
            for (r, p) in rc4.by_ref().zip(pc4.by_ref()) {
                let b = wasm_load4_i16(p.as_ptr());
                let rv = wasm_load4_i16(r.as_ptr());
                a = wasm_paeth_step_i16(rv, a, b, c, mask_ff);
                core::ptr::write_unaligned(r.as_mut_ptr().cast::<u32>(), wasm_pack4_i16(a));
                c = b;
            }
            (wasm_pack4_i16(a), wasm_pack4_i16(c))
        };
        let a_arr = [a_word as u8, (a_word >> 8) as u8, (a_word >> 16) as u8];
        let c_arr = [c_word as u8, (c_word >> 8) as u8, (c_word >> 16) as u8];
        for (((r, &p), &av), &cv) in rc4
            .into_remainder()
            .iter_mut()
            .zip(pc4.remainder())
            .zip(&a_arr)
            .zip(&c_arr)
        {
            *r = r.wrapping_add(paeth_scalar(av, p, cv));
        }
    }

    #[cfg(not(any(
        all(target_arch = "aarch64", target_endian = "little"),
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        let mut a0 = 0i32;
        let mut a1 = 0i32;
        let mut a2 = 0i32;
        let mut a3 = 0i32;
        let mut c0 = 0i32;
        let mut c1 = 0i32;
        let mut c2 = 0i32;
        let mut c3 = 0i32;
        let mut rc = row.chunks_exact_mut(4);
        let mut pc = previous.chunks_exact(4);
        for (r, p) in rc.by_ref().zip(pc.by_ref()) {
            let b0 = i32::from(p[0]);
            let b1 = i32::from(p[1]);
            let b2 = i32::from(p[2]);
            let b3 = i32::from(p[3]);
            a0 = paeth_step_i32(i32::from(r[0]), a0, b0, c0);
            a1 = paeth_step_i32(i32::from(r[1]), a1, b1, c1);
            a2 = paeth_step_i32(i32::from(r[2]), a2, b2, c2);
            a3 = paeth_step_i32(i32::from(r[3]), a3, b3, c3);
            r[0] = a0 as u8;
            r[1] = a1 as u8;
            r[2] = a2 as u8;
            r[3] = a3 as u8;
            c0 = b0;
            c1 = b1;
            c2 = b2;
            c3 = b3;
        }
        let a_arr = [a0 as u8, a1 as u8, a2 as u8];
        let c_arr = [c0 as u8, c1 as u8, c2 as u8];
        for (((r, &p), &av), &cv) in rc
            .into_remainder()
            .iter_mut()
            .zip(pc.remainder())
            .zip(&a_arr)
            .zip(&c_arr)
        {
            *r = r.wrapping_add(paeth_scalar(av, p, cv));
        }
    }
}

#[inline]
fn unfilter_paeth_generic(row: &mut [u8], previous: &[u8], channels: usize) {
    let len = row.len();
    let prefix = channels.min(len);
    for (r, &p) in row[..prefix].iter_mut().zip(&previous[..prefix]) {
        *r = r.wrapping_add(p);
    }
    let row_ptr = row.as_mut_ptr();
    let prev_ptr = previous.as_ptr();
    // SAFETY: `prefix <= i < len` and `row.len() == previous.len() == len`.
    unsafe {
        for i in prefix..len {
            let left = *row_ptr.add(i.wrapping_sub(channels));
            let up = *prev_ptr.add(i);
            let ul = *prev_ptr.add(i.wrapping_sub(channels));
            *row_ptr.add(i) = (*row_ptr.add(i)).wrapping_add(paeth_scalar(left, up, ul));
        }
    }
}
