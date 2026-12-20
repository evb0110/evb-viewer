//! The inverse Dubuc-Deslauriers-Lemire (4,4) wavelet transform.

use super::*;

// ---- Inverse Dubuc-Deslauriers-Lemire (4,4) wavelet transform ---------------
//
// Two passes per resolution level:
//   1. Column pass (lifting + prediction along rows of subsampled columns)
//   2. Row pass (lifting + prediction along columns of subsampled rows)
//
// The column pass is transposed for cache efficiency.
//
// When `s == 1` (the final, highest-resolution level) the column indices are
// contiguous, so we can process 8 columns per iteration using `wide::i32x8`.

/// Load 8 `i16` values at stride `s` starting at `slice[phys_off]`.
///
/// Reads `slice[phys_off + j*s]` for j = 0..7. For s=1 this is identical to
/// [`load8`]. For s=2 and s=4 the AArch64 path uses `ld2`/`ld4` to deinterleave
/// in a single instruction; other targets use scalar loads that LLVM may
/// auto-vectorize.
#[inline(always)]
pub(super) fn load8s(slice: &[i16], phys_off: usize, s: usize) -> i32x8 {
    // s=1 fast path: single contiguous load + sign-extend.  Checked FIRST so that
    // the s=1 branch is a single cmp+b (not taken on s≠1) rather than a 5-branch
    // dispatch chain inside load8s_neon.
    if s == 1 {
        #[cfg(target_arch = "aarch64")]
        {
            #[allow(unsafe_code)]
            return unsafe { load8s_s1_neon(slice, phys_off) };
        }
        // x86_64 + AVX2 enabled at compile time: `vpmovsxwd ymm, [mem]` is one
        // instruction (movdqu + vpmovsxwd, fused on most µarchs). Compile-time
        // gating keeps the hot loop branch-free; runtime detection in this loop
        // would dominate the kernel.
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        {
            #[allow(unsafe_code)]
            return unsafe { load8s_s1_avx2(slice, phys_off) };
        }
        // WASM simd128 compile-time path: `i32x4.extend_low/high_i16x8_s` sign-extends
        // 8×i16 → 8×i32 in two 128-bit ops, avoiding 8 scalar cast+store pairs.
        // On WASM, `wide::i32x8` is `{a: i32x4, b: i32x4}` where each `i32x4` is
        // `repr(transparent)` over `v128`, so [lo, hi]: [v128; 2] transmutes cleanly.
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            #[allow(unsafe_code)]
            return unsafe { load8s_s1_simd128(slice, phys_off) };
        }
        // x86_64 baseline (SSE2, no AVX2): one unaligned load, then sign-extend
        // each half with unpack + arithmetic shift. Written out so that the form
        // does not depend on how LLVM vectorises eight scalar loads (WIDE_1_7_BUMP).
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        {
            #[allow(unsafe_code)]
            return unsafe { load8s_s1_sse2(slice, phys_off) };
        }
        #[allow(unsafe_code, unreachable_code)]
        return unsafe {
            // SAFETY: caller ensures phys_off+7 < slice.len().
            let arr: [i16; 8] = core::ptr::read(slice.as_ptr().add(phys_off) as *const [i16; 8]);
            i32x8::from([
                arr[0] as i32,
                arr[1] as i32,
                arr[2] as i32,
                arr[3] as i32,
                arr[4] as i32,
                arr[5] as i32,
                arr[6] as i32,
                arr[7] as i32,
            ])
        };
    }
    #[cfg(target_arch = "aarch64")]
    if s == 2 || s == 4 {
        #[allow(unsafe_code)]
        return unsafe { load8s_neon(slice, phys_off, s) };
    }
    i32x8::from([
        slice[phys_off] as i32,
        slice[phys_off + s] as i32,
        slice[phys_off + 2 * s] as i32,
        slice[phys_off + 3 * s] as i32,
        slice[phys_off + 4 * s] as i32,
        slice[phys_off + 5 * s] as i32,
        slice[phys_off + 6 * s] as i32,
        slice[phys_off + 7 * s] as i32,
    ])
}

/// Store 8 `i32x8` values (truncated to `i16`) at stride `s` starting at `slice[phys_off]`.
///
/// Writes `slice[phys_off + j*s] = v[j] as i16` for j = 0..7. Interleaved positions
/// (those not at multiples of `s`) are left unchanged.
#[inline(always)]
pub(super) fn store8s(slice: &mut [i16], phys_off: usize, s: usize, v: i32x8) {
    // s=1 fast path: narrow and store contiguously.  Same reasoning as load8s.
    if s == 1 {
        #[cfg(target_arch = "aarch64")]
        {
            #[allow(unsafe_code)]
            return unsafe { store8s_s1_neon(slice, phys_off, v) };
        }
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        {
            #[allow(unsafe_code)]
            return unsafe { store8s_s1_avx2(slice, phys_off, v) };
        }
        // WASM simd128: byte-shuffle to pack the low halfword of each i32 lane into
        // a contiguous i16x8.  Indices 0,1,4,5,8,9,12,13 pick bytes 0-1 of each 4-byte
        // i32 from the low half (lo), and indices 16,17,20,21,24,25,28,29 do the same
        // for the high half (hi).  This matches the truncating `as i16` semantics
        // (not saturating narrow) and mirrors the AVX2 byte-shuffle approach.
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            #[allow(unsafe_code)]
            return unsafe { store8s_s1_simd128(slice, phys_off, v) };
        }
        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(target_feature = "avx2")
        ))]
        {
            #[allow(unsafe_code)]
            return unsafe { store8s_s1_sse2(slice, phys_off, v) };
        }
        #[allow(unsafe_code, unreachable_code)]
        return unsafe {
            // SAFETY: caller ensures phys_off+7 < slice.len().
            let a = v.to_array();
            let narrow: [i16; 8] = [
                a[0] as i16,
                a[1] as i16,
                a[2] as i16,
                a[3] as i16,
                a[4] as i16,
                a[5] as i16,
                a[6] as i16,
                a[7] as i16,
            ];
            core::ptr::write(slice.as_mut_ptr().add(phys_off) as *mut [i16; 8], narrow);
        };
    }
    #[cfg(target_arch = "aarch64")]
    if s == 2 || s == 4 {
        #[allow(unsafe_code)]
        return unsafe { store8s_neon(slice, phys_off, s, v) };
    }
    let a = v.to_array();
    for j in 0..8 {
        slice[phys_off + j * s] = a[j] as i16;
    }
}

// ---- AArch64 NEON stride load/store -----------------------------------------
//
// ld2 deinterleaves 16 consecutive i16s into two vectors (even, odd).
// ld4 deinterleaves 32 consecutive i16s into four vectors.
// After widening the target lane to i32, `lifting_even` / `predict_inner`
// run on i32x8 exactly as for s=1.
// On store, we re-interleave the updated even lane with the unchanged odd lanes.

#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
#[inline]
pub(super) unsafe fn load8s_s1_neon(slice: &[i16], phys_off: usize) -> i32x8 {
    use core::arch::aarch64::*;
    let v16 = vld1q_s16(slice.as_ptr().add(phys_off));
    let lo = vmovl_s16(vget_low_s16(v16));
    let hi = vmovl_high_s16(v16);
    core::mem::transmute::<[int32x4_t; 2], i32x8>([lo, hi])
}

#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
#[inline]
pub(super) unsafe fn store8s_s1_neon(slice: &mut [i16], phys_off: usize, v: i32x8) {
    use core::arch::aarch64::*;
    let [lo, hi] = core::mem::transmute::<i32x8, [int32x4_t; 2]>(v);
    let v16 = vcombine_s16(vmovn_s32(lo), vmovn_s32(hi));
    vst1q_s16(slice.as_mut_ptr().add(phys_off), v16);
}

#[cfg(target_arch = "aarch64")]
// s=1 is handled directly by load8s_s1_neon/store8s_s1_neon.
// This function only needs to handle s=2 and s=4.
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
pub(super) unsafe fn load8s_neon(slice: &[i16], phys_off: usize, s: usize) -> i32x8 {
    use core::arch::aarch64::*;
    let ptr = slice.as_ptr().add(phys_off);
    let target: int16x8_t = if s == 2 {
        vld2q_s16(ptr).0
    } else {
        // s == 4
        vld4q_s16(ptr).0
    };
    let lo = vmovl_s16(vget_low_s16(target));
    let hi = vmovl_high_s16(target);
    core::mem::transmute::<[int32x4_t; 2], i32x8>([lo, hi])
}

// ---- x86_64 AVX2 stride-1 load/store ---------------------------------------
//
// `vpmovsxwd ymm, [mem]` sign-extends 8×i16 → 8×i32 in one fused load+convert.
// Truncating narrow i32x8 → i16x8 has no native AVX2 instruction (the only
// pack ops saturate); we emulate it with a per-lane byte shuffle that gathers
// the low halfword of each i32 lane, then a 64-bit lane permute to combine
// the two 128-bit halves.
//
// `i32x8` ↔ `__m256i` are layout-compatible on x86_64 with AVX2 enabled
// (`wide` uses `__m256i` internally), and the existing `C16: i32x8 = transmute([16i32; 8])`
// pattern at line ~1639 already relies on this. Both are 32 bytes.

#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn, dead_code)]
#[target_feature(enable = "avx2")]
#[inline]
pub(super) unsafe fn load8s_s1_avx2(slice: &[i16], phys_off: usize) -> i32x8 {
    use core::arch::x86_64::*;
    let ptr = slice.as_ptr().add(phys_off) as *const __m128i;
    let v16 = _mm_loadu_si128(ptr);
    let v32 = _mm256_cvtepi16_epi32(v16);
    let arr: [i32; 8] = core::mem::transmute(v32);
    i32x8::from(arr)
}

#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn, dead_code)]
#[target_feature(enable = "avx2")]
#[inline]
pub(super) unsafe fn store8s_s1_avx2(slice: &mut [i16], phys_off: usize, v: i32x8) {
    use core::arch::x86_64::*;
    let arr: [i32; 8] = v.to_array();
    let v32: __m256i = core::mem::transmute(arr);
    // Per-lane byte shuffle: pack low halfwords of each i32 into the low 64 bits
    // of each 128-bit lane. _mm256_shuffle_epi8 is per-128-bit-lane, so the same
    // 16-byte mask applies to both halves.
    let shuf = _mm256_setr_epi8(
        0, 1, 4, 5, 8, 9, 12, 13, -1, -1, -1, -1, -1, -1, -1, -1, 0, 1, 4, 5, 8, 9, 12, 13, -1, -1,
        -1, -1, -1, -1, -1, -1,
    );
    let shuffled = _mm256_shuffle_epi8(v32, shuf);
    // 64-bit lanes after shuffle: [lo_packed | zeros | hi_packed | zeros].
    // Permute to bring [lo_packed | hi_packed] into the low 128 bits.
    // Imm 0b00_00_10_00 = lane 0 → 0 (lo_packed), lane 1 → 2 (hi_packed).
    let permuted = _mm256_permute4x64_epi64::<0b00_00_10_00>(shuffled);
    let result = _mm256_castsi256_si128(permuted);
    let ptr = slice.as_mut_ptr().add(phys_off) as *mut __m128i;
    _mm_storeu_si128(ptr, result);
}

// ---- x86_64 SSE2 stride-1 load/store ----------------------------------------
//
// Without AVX2, `wide::i32x8` is `{a: i32x4, b: i32x4}` (`repr(C, align(32))`),
// each half one `__m128i`, so `[__m128i; 2]` has the same size and field order.
//
// Load: `punpck{l,h}wd v, v` puts each i16 in the high half of an i32 lane;
// `psrad 16` then sign-extends it.
// Store: `pslld 16` + `psrad 16` sign-extends the low halfword of each lane, so
// the saturating `packssdw` never saturates and gives the truncating `as i16`.

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(target_feature = "avx2")
))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[inline(always)]
pub(super) unsafe fn load8s_s1_sse2(slice: &[i16], phys_off: usize) -> i32x8 {
    use core::arch::x86_64::*;
    let v16 = _mm_loadu_si128(slice.as_ptr().add(phys_off) as *const __m128i);
    let lo = _mm_srai_epi32::<16>(_mm_unpacklo_epi16(v16, v16));
    let hi = _mm_srai_epi32::<16>(_mm_unpackhi_epi16(v16, v16));
    core::mem::transmute::<[__m128i; 2], i32x8>([lo, hi])
}

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(target_feature = "avx2")
))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[inline(always)]
pub(super) unsafe fn store8s_s1_sse2(slice: &mut [i16], phys_off: usize, v: i32x8) {
    use core::arch::x86_64::*;
    let [lo, hi] = core::mem::transmute::<i32x8, [__m128i; 2]>(v);
    let lo = _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(lo));
    let hi = _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(hi));
    let packed = _mm_packs_epi32(lo, hi);
    _mm_storeu_si128(slice.as_mut_ptr().add(phys_off) as *mut __m128i, packed);
}

#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
pub(super) unsafe fn store8s_neon(slice: &mut [i16], phys_off: usize, s: usize, v: i32x8) {
    use core::arch::aarch64::*;
    let ptr = slice.as_mut_ptr().add(phys_off);
    // Narrow v (i32x8) back to i16x8 via vmovn (truncate low 16 bits)
    let v_arr = core::mem::transmute::<[i32; 8], [int32x4_t; 2]>(v.to_array());
    let new_vals = vcombine_s16(vmovn_s32(v_arr[0]), vmovn_s32(v_arr[1]));
    // For s=2,4: scatter-store 8 i16s to stride-s positions.
    // Using 8 individual str h avoids the extra vld2/vld4 that would be needed
    // to preserve interleaved odd lanes before a vst2/vst4.
    // Each str h targets the same ~16-byte cache region (already hot from load8s).
    let a: [i16; 8] = core::mem::transmute(new_vals);
    for (j, &val) in a.iter().enumerate() {
        *ptr.add(j * s) = val;
    }
}

// ---- WASM simd128 stride-1 load/store ----------------------------------------
//
// On WASM simd128, `wide::i32x8` compiles to `{a: i32x4, b: i32x4}` where each
// `i32x4` is `repr(transparent)` over `v128`.  The struct is `repr(C, align(32))`
// so it is memory-compatible with `[v128; 2]` (two consecutive 128-bit values).
//
// Load: `i32x4.extend_low_i16x8_s` / `i32x4.extend_high_i16x8_s` each produce one
// `v128` of 4×i32 from the low/high 4 lanes of an i16x8, sign-extending in a single
// WASM instruction (equivalent to `_mm256_cvtepi16_epi32` on AVX2 but in two 128-bit
// ops).
//
// Store: `i8x16_shuffle` with constant mask picks bytes 0,1,4,5,8,9,12,13 from the
// low half and 0,1,4,5,8,9,12,13 from the high half (as indices 16..31 into the
// second operand), packing the low 2 bytes of each 4-byte i32 lane into a contiguous
// 16-byte i16x8.  This is the truncating `as i16` cast (not saturating), matching
// the scalar fallback and the AVX2 byte-shuffle approach.

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn, dead_code)]
#[target_feature(enable = "simd128")]
#[inline]
pub(super) unsafe fn load8s_s1_simd128(slice: &[i16], phys_off: usize) -> i32x8 {
    use core::arch::wasm32::*;
    // Load 8 consecutive i16 (16 bytes) as a v128.
    let v16 = v128_load(slice.as_ptr().add(phys_off) as *const v128);
    // Sign-extend lower 4 i16 → i32x4 and upper 4 i16 → i32x4.
    let lo = i32x4_extend_low_i16x8(v16);
    let hi = i32x4_extend_high_i16x8(v16);
    // Transmute [v128; 2] → i32x8.  On WASM simd128, i32x8 is {a: i32x4(v128), b: i32x4(v128)}
    // (repr(C, align(32))), layout-compatible with two consecutive v128 values.
    core::mem::transmute::<[v128; 2], i32x8>([lo, hi])
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn, dead_code)]
#[target_feature(enable = "simd128")]
#[inline]
pub(super) unsafe fn store8s_s1_simd128(slice: &mut [i16], phys_off: usize, v: i32x8) {
    use core::arch::wasm32::*;
    // Transmute i32x8 → [v128; 2] (lo = lower 4 lanes, hi = upper 4 lanes).
    let [lo, hi]: [v128; 2] = core::mem::transmute(v);
    // Pack low halfwords of each i32 lane via constant byte-shuffle.
    // Indices 0,1,4,5,8,9,12,13 select bytes 0-1 of lanes 0-3 from `lo` (first operand).
    // Indices 16,17,20,21,24,25,28,29 select bytes 0-1 of lanes 0-3 from `hi` (second operand).
    // Result is 8 consecutive i16 values, truncating i32→i16 (low 16 bits only).
    let out = i8x16_shuffle::<0, 1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21, 24, 25, 28, 29>(lo, hi);
    v128_store(slice.as_mut_ptr().add(phys_off) as *mut v128, out);
}

/// Gather one `i16` value from each of 8 consecutive rows at column index `k`.
///
/// `offs[i]` is the start offset `row_i * stride` for row `i`.
///
/// # Safety
/// Caller must ensure `offs[i] + k < data.len()` for all `i in 0..8`.
#[inline(always)]
#[allow(unsafe_code)]
pub(super) fn load_rows8(data: &[i16], offs: &[usize; 8], k: usize) -> i32x8 {
    // SAFETY: caller guarantees offs[i]+k is in bounds for all i.
    unsafe {
        i32x8::from([
            *data.get_unchecked(offs[0] + k) as i32,
            *data.get_unchecked(offs[1] + k) as i32,
            *data.get_unchecked(offs[2] + k) as i32,
            *data.get_unchecked(offs[3] + k) as i32,
            *data.get_unchecked(offs[4] + k) as i32,
            *data.get_unchecked(offs[5] + k) as i32,
            *data.get_unchecked(offs[6] + k) as i32,
            *data.get_unchecked(offs[7] + k) as i32,
        ])
    }
}

/// Scatter one value from `v` to each of 8 consecutive rows at column index `k`.
///
/// # Safety
/// Caller must ensure `offs[i] + k < data.len()` for all `i in 0..8`.
#[inline(always)]
#[allow(unsafe_code)]
pub(super) fn store_rows8(data: &mut [i16], offs: &[usize; 8], k: usize, v: i32x8) {
    let a = v.to_array();
    // SAFETY: caller guarantees offs[i]+k is in bounds for all i.
    unsafe {
        *data.get_unchecked_mut(offs[0] + k) = a[0] as i16;
        *data.get_unchecked_mut(offs[1] + k) = a[1] as i16;
        *data.get_unchecked_mut(offs[2] + k) = a[2] as i16;
        *data.get_unchecked_mut(offs[3] + k) = a[3] as i16;
        *data.get_unchecked_mut(offs[4] + k) = a[4] as i16;
        *data.get_unchecked_mut(offs[5] + k) = a[5] as i16;
        *data.get_unchecked_mut(offs[6] + k) = a[6] as i16;
        *data.get_unchecked_mut(offs[7] + k) = a[7] as i16;
    }
}

// Compile-time rounding constants — avoids the `memcpy` call that
// `i32x8::splat(N)` generates on AArch64 (LLVM doesn't hoist splat to movi.4s).
// SAFETY: [i32; 8] and i32x8 have identical representations (8 × 4-byte i32,
// 32-byte size); the transmute is value-preserving.
#[allow(unsafe_code)]
pub(super) const C16: i32x8 = unsafe { core::mem::transmute([16i32; 8]) };
#[allow(unsafe_code)]
pub(super) const C8: i32x8 = unsafe { core::mem::transmute([8i32; 8]) };
#[allow(unsafe_code)]
pub(super) const C1: i32x8 = unsafe { core::mem::transmute([1i32; 8]) };

/// Lifting filter: `data[idx] -= ((9*(p1+n1) - (p3+n3) + 16) >> 5)`
#[inline(always)]
pub(super) fn lifting_even(cur: i32x8, p1: i32x8, n1: i32x8, p3: i32x8, n3: i32x8) -> i32x8 {
    let a = p1 + n1;
    let c = p3 + n3;
    cur - (((a << 3) + a - c + C16) >> 5)
}

/// Prediction filter (inner): `data[idx] += ((9*(p1+n1) - (p3+n3) + 8) >> 4)`
#[inline(always)]
pub(super) fn predict_inner(cur: i32x8, p1: i32x8, n1: i32x8, p3: i32x8, n3: i32x8) -> i32x8 {
    let a = p1 + n1;
    cur + (((a << 3) + a - (p3 + n3) + C8) >> 4)
}

/// Prediction filter (boundary): `data[idx] += ((p + n + 1) >> 1)`
#[inline(always)]
pub(super) fn predict_avg(cur: i32x8, p: i32x8, n: i32x8) -> i32x8 {
    cur + ((p + n + C1) >> 1)
}

/// AArch64 NEON horizontal row pass for s=1.
///
/// Processes each row independently using `vld2q_s16` to deinterleave even/odd
/// positions and `vextq_s16` for the 5-tap sliding-window neighbors, eliminating
/// the scatter loads (`8×ldrh`) used by the vertical 8-rows-at-a-time path.
///
/// # Even pass (lifting)
/// For each chunk of 8 even positions (`chunk*16 .. chunk*16+15`):
/// ```text
///   vld2q_s16(chunk*16)     → curr_even[0..8], curr_odd[0..8]
///   vld2q_s16((chunk+1)*16) → next_even (for n3)
///   p1 = vextq_s16(prev_odd, curr_odd, 7)
///   n1 = curr_odd
///   p3 = vextq_s16(prev_odd, curr_odd, 6)
///   n3 = vextq_s16(curr_odd, next_odd, 1)
/// ```
///
/// # Odd pass (prediction)
/// For each chunk of 8 inner odd positions at `3+chunk*16, 5+..., 17+chunk*16`:
/// ```text
///   pair1 = vld2q_s16(chunk*16)     → p3=.0, odds_lo=.1
///   pair2 = vld2q_s16((chunk+1)*16) → next_even=.0, odds_hi=.1
///   curr_odds = vextq_s16(odds_lo, odds_hi, 1)
///   p1 = vextq_s16(p3, next_even, 1)
///   n1 = vextq_s16(p3, next_even, 2)
///   n3 = vextq_s16(p3, next_even, 3)
/// ```
///
/// # Safety
/// `data[row_off .. row_off+width]` must be valid. `width >= 1`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
pub(super) unsafe fn row_pass_neon_s1_row(data: &mut [i16], row_off: usize, width: usize) {
    use core::arch::aarch64::*;

    let kmax = width - 1;
    let border = kmax.saturating_sub(3);
    let ptr = data.as_mut_ptr().add(row_off);

    // Number of NEON even chunks: need next chunk fully in bounds for n3.
    // Condition: (chunk+1)*16+15 < width  →  chunk < (width-31)/16.
    let even_chunks = if width >= 32 { (width - 31) / 16 } else { 0 };

    // ── Even pass (lifting) ────────────────────────────────────────────────────

    let mut prev_odd = vdupq_n_s16(0i16);
    let mut curr_pair = if even_chunks > 0 {
        vld2q_s16(ptr as *const i16)
    } else {
        int16x8x2_t(vdupq_n_s16(0), vdupq_n_s16(0))
    };

    for chunk in 0..even_chunks {
        let next_pair = vld2q_s16(ptr.add((chunk + 1) * 16) as *const i16);
        let curr_even = curr_pair.0;
        let curr_odd = curr_pair.1;
        let next_odd = next_pair.1;

        let p1 = vextq_s16::<7>(prev_odd, curr_odd);
        let n1 = curr_odd;
        let p3 = vextq_s16::<6>(prev_odd, curr_odd);
        let n3 = vextq_s16::<1>(curr_odd, next_odd);

        // cur -= ((9*(p1+n1) - (p3+n3) + 16) >> 5)
        macro_rules! lift {
            ($ce:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
                let a = vaddq_s32($p1, $n1);
                let c = vaddq_s32($p3, $n3);
                let nine_a = vaddq_s32(vshlq_n_s32::<3>(a), a);
                let delta = vshrq_n_s32::<5>(vsubq_s32(vaddq_s32(nine_a, vdupq_n_s32(16i32)), c));
                vsubq_s32($ce, delta)
            }};
        }

        let new_lo = lift!(
            vmovl_s16(vget_low_s16(curr_even)),
            vmovl_s16(vget_low_s16(p1)),
            vmovl_s16(vget_low_s16(n1)),
            vmovl_s16(vget_low_s16(p3)),
            vmovl_s16(vget_low_s16(n3))
        );
        let new_hi = lift!(
            vmovl_high_s16(curr_even),
            vmovl_high_s16(p1),
            vmovl_high_s16(n1),
            vmovl_high_s16(p3),
            vmovl_high_s16(n3)
        );
        let new_evens = vcombine_s16(vmovn_s32(new_lo), vmovn_s32(new_hi));

        vst2q_s16(ptr.add(chunk * 16), int16x8x2_t(new_evens, curr_odd));

        prev_odd = curr_odd;
        curr_pair = next_pair;
    }

    // Scalar even tail: k = even_chunks*16, +2, ... <= kmax.
    // State just before the first advance: prev1=prev_odd[6], next1=prev_odd[7], next3=data[k+1].
    {
        let k_start = even_chunks * 16;
        let mut prev1 = if even_chunks > 0 {
            vgetq_lane_s16::<6>(prev_odd) as i32
        } else {
            0
        };
        let mut next1 = if even_chunks > 0 {
            vgetq_lane_s16::<7>(prev_odd) as i32
        } else {
            0
        };
        let mut next3 = if k_start < kmax {
            *data.get_unchecked(row_off + k_start + 1) as i32
        } else {
            0
        };
        let mut k = k_start;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else if k == 2 || k == 4 {
                // DjVuLibre `filter_bh` keeps the previous a3 here.
                next1
            } else {
                0
            };
            let a = prev1 + next1;
            let c = prev3 + next3;
            let idx = row_off + k;
            *data.get_unchecked_mut(idx) =
                (*data.get_unchecked(idx) as i32 - (((a << 3) + a - c + 16) >> 5)) as i16;
            k += 2;
        }
    }

    // ── Odd pass (prediction) ──────────────────────────────────────────────────

    if kmax < 1 {
        return;
    }

    // k=1: always predict_avg (or +=prev if k==kmax)
    {
        let p1 = *data.get_unchecked(row_off) as i32;
        let idx1 = row_off + 1;
        if 1 < kmax {
            let n1 = *data.get_unchecked(row_off + 2) as i32;
            *data.get_unchecked_mut(idx1) =
                (*data.get_unchecked(idx1) as i32 + ((p1 + n1 + 1) >> 1)) as i16;
        } else {
            *data.get_unchecked_mut(idx1) = (*data.get_unchecked(idx1) as i32 + p1) as i16;
        }
    }

    // NEON inner odd chunks: predict_inner for k=3,5,...,17+chunk*16.
    // Safety: need (chunk+1)*16+15 < width AND 17+chunk*16 <= border (= kmax-3).
    // Combined: chunk < (width-31)/16 (same as even_chunks).
    // Inner check: 17+chunk*16 <= kmax-3  →  chunk <= (kmax-20)/16.
    let odd_chunks = if kmax >= 20 {
        even_chunks.min((kmax - 20) / 16 + 1)
    } else {
        0
    };

    // pair1: evens[chunk*8..+7] in .0, odds[chunk*8..+7] in .1. It carries
    // over from the previous chunk's `pair2`. Reloading it would read across
    // the 16 samples just stored at `chunk * 16 + 2`; the partial overlap
    // defeats store-to-load forwarding and stalls every chunk. Only its
    // lane-0 odd changed since the load, and that lane is never used
    // (`curr_odds` starts at lane 1).
    let mut pair1 = if odd_chunks > 0 {
        vld2q_s16(ptr as *const i16)
    } else {
        int16x8x2_t(vdupq_n_s16(0), vdupq_n_s16(0))
    };
    for chunk in 0..odd_chunks {
        // pair2: evens[(chunk+1)*8..+7] in .0, odds[(chunk+1)*8..+7] in .1
        let pair2 = vld2q_s16(ptr.add((chunk + 1) * 16) as *const i16);

        // 8 inner odds at physical positions 3+chunk*16, 5+..., 17+chunk*16
        let curr_odds = vextq_s16::<1>(pair1.1, pair2.1);

        // Even neighbors for predict_inner:
        // p3[i] = even at k_odd-3 = chunk*16+2i → pair1.0[i]
        // p1[i] = even at k_odd-1 = chunk*16+2i+2 → vextq(pair1.0, pair2.0, 1)[i]
        // n1[i] = even at k_odd+1 = chunk*16+2i+4 → vextq(pair1.0, pair2.0, 2)[i]
        // n3[i] = even at k_odd+3 = chunk*16+2i+6 → vextq(pair1.0, pair2.0, 3)[i]
        let p3_e = pair1.0;
        let p1_e = vextq_s16::<1>(pair1.0, pair2.0); // also = unchanged evens for store
        let n1_e = vextq_s16::<2>(pair1.0, pair2.0);
        let n3_e = vextq_s16::<3>(pair1.0, pair2.0);

        // cur += ((9*(p1+n1) - (p3+n3) + 8) >> 4)
        macro_rules! predict {
            ($co:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
                let a = vaddq_s32($p1, $n1);
                let c = vaddq_s32($p3, $n3);
                let nine_a = vaddq_s32(vshlq_n_s32::<3>(a), a);
                let delta = vshrq_n_s32::<4>(vsubq_s32(vaddq_s32(nine_a, vdupq_n_s32(8i32)), c));
                vaddq_s32($co, delta)
            }};
        }

        let new_lo = predict!(
            vmovl_s16(vget_low_s16(curr_odds)),
            vmovl_s16(vget_low_s16(p1_e)),
            vmovl_s16(vget_low_s16(n1_e)),
            vmovl_s16(vget_low_s16(p3_e)),
            vmovl_s16(vget_low_s16(n3_e))
        );
        let new_hi = predict!(
            vmovl_high_s16(curr_odds),
            vmovl_high_s16(p1_e),
            vmovl_high_s16(n1_e),
            vmovl_high_s16(p3_e),
            vmovl_high_s16(n3_e)
        );
        let new_odds = vcombine_s16(vmovn_s32(new_lo), vmovn_s32(new_hi));

        // Store: evens at chunk*16+2,+4,...,+16 unchanged (= p1_e), odds updated.
        vst2q_s16(ptr.add(chunk * 16 + 2), int16x8x2_t(p1_e, new_odds));
        pair1 = pair2;
    }

    // Scalar odd tail: k = 3+odd_chunks*16, ..., kmax (inner then boundary).
    // State before the advance at k_scalar: prev1=data[k-3], next1=data[k-1], next3=data[k+1].
    if kmax >= 3 {
        let k_scalar = 3 + odd_chunks * 16;
        let mut prev1 = *data.get_unchecked(row_off + k_scalar - 3) as i32;
        let mut next1 = *data.get_unchecked(row_off + k_scalar - 1) as i32;
        let mut next3 = if k_scalar < kmax {
            *data.get_unchecked(row_off + k_scalar + 1) as i32
        } else {
            0
        };
        let mut k = k_scalar;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else {
                0
            };
            let idx = row_off + k;
            if k <= border {
                let a = prev1 + next1;
                let c = prev3 + next3;
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + (((a << 3) + a - c + 8) >> 4)) as i16;
            } else if k < kmax {
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + ((prev1 + next1 + 1) >> 1)) as i16;
            } else {
                *data.get_unchecked_mut(idx) = (*data.get_unchecked(idx) as i32 + prev1) as i16;
            }
            k += 2;
        }
    }
}

/// x86_64 AVX2 horizontal row pass for s=1.
///
/// Structural mirror of `row_pass_neon_s1_row`: deinterleaves 16 contiguous i16
/// into `(evens, odds)` with `_mm256_shuffle_epi8` + `_mm256_permute4x64_epi64`,
/// slides neighbors with `_mm_alignr_epi8`, and runs the 8-wide i32 lifting and
/// prediction arithmetic in 256-bit AVX2 lanes. Carries `curr_pair = next_pair`
/// across iterations in both the even and odd passes.
///
/// # Safety
/// Caller must verify AVX2 support and ensure `data[row_off..row_off + width]`
/// is valid with `width >= 1`.
#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn row_pass_avx2_s1_row(data: &mut [i16], row_off: usize, width: usize) {
    use core::arch::x86_64::*;

    let kmax = width - 1;
    let border = kmax.saturating_sub(3);
    let ptr = data.as_mut_ptr().add(row_off);

    let even_chunks = if width >= 32 { (width - 31) / 16 } else { 0 };

    let deint_shuf = _mm256_setr_epi8(
        0, 1, 4, 5, 8, 9, 12, 13, 2, 3, 6, 7, 10, 11, 14, 15, 0, 1, 4, 5, 8, 9, 12, 13, 2, 3, 6, 7,
        10, 11, 14, 15,
    );
    let pack_shuf = _mm256_setr_epi8(
        0, 1, 4, 5, 8, 9, 12, 13, -1, -1, -1, -1, -1, -1, -1, -1, 0, 1, 4, 5, 8, 9, 12, 13, -1, -1,
        -1, -1, -1, -1, -1, -1,
    );
    let c16 = _mm256_set1_epi32(16);
    let c8 = _mm256_set1_epi32(8);

    // ── Even pass (lifting) ────────────────────────────────────────────────────

    let mut prev_odd = _mm_setzero_si128();
    let mut curr_pair = if even_chunks > 0 {
        let raw = _mm256_loadu_si256(ptr as *const __m256i);
        let perm = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_shuffle_epi8(raw, deint_shuf));
        (
            _mm256_castsi256_si128(perm),
            _mm256_extracti128_si256::<1>(perm),
        )
    } else {
        (_mm_setzero_si128(), _mm_setzero_si128())
    };

    for chunk in 0..even_chunks {
        let raw_next = _mm256_loadu_si256(ptr.add((chunk + 1) * 16) as *const __m256i);
        let perm_next =
            _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_shuffle_epi8(raw_next, deint_shuf));
        let next_pair = (
            _mm256_castsi256_si128(perm_next),
            _mm256_extracti128_si256::<1>(perm_next),
        );

        let curr_even = curr_pair.0;
        let curr_odd = curr_pair.1;
        let next_odd = next_pair.1;

        let p1 = _mm_alignr_epi8::<14>(curr_odd, prev_odd);
        let n1 = curr_odd;
        let p3 = _mm_alignr_epi8::<12>(curr_odd, prev_odd);
        let n3 = _mm_alignr_epi8::<2>(next_odd, curr_odd);

        let ce32 = _mm256_cvtepi16_epi32(curr_even);
        let a = _mm256_add_epi32(_mm256_cvtepi16_epi32(p1), _mm256_cvtepi16_epi32(n1));
        let c = _mm256_add_epi32(_mm256_cvtepi16_epi32(p3), _mm256_cvtepi16_epi32(n3));
        let nine_a = _mm256_add_epi32(_mm256_slli_epi32::<3>(a), a);
        let delta = _mm256_srai_epi32::<5>(_mm256_sub_epi32(_mm256_add_epi32(nine_a, c16), c));
        let res32 = _mm256_sub_epi32(ce32, delta);

        let new_evens = _mm256_castsi256_si128(_mm256_permute4x64_epi64::<0b00_00_10_00>(
            _mm256_shuffle_epi8(res32, pack_shuf),
        ));

        let dst = ptr.add(chunk * 16) as *mut __m128i;
        _mm_storeu_si128(dst, _mm_unpacklo_epi16(new_evens, curr_odd));
        _mm_storeu_si128(dst.add(1), _mm_unpackhi_epi16(new_evens, curr_odd));

        prev_odd = curr_odd;
        curr_pair = next_pair;
    }

    // Scalar even tail: k = even_chunks*16, +2, ... <= kmax.
    {
        let k_start = even_chunks * 16;
        let mut prev1 = if even_chunks > 0 {
            _mm_extract_epi16::<6>(prev_odd) as i16 as i32
        } else {
            0
        };
        let mut next1 = if even_chunks > 0 {
            _mm_extract_epi16::<7>(prev_odd) as i16 as i32
        } else {
            0
        };
        let mut next3 = if k_start < kmax {
            *data.get_unchecked(row_off + k_start + 1) as i32
        } else {
            0
        };
        let mut k = k_start;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else if k == 2 || k == 4 {
                next1
            } else {
                0
            };
            let a = prev1 + next1;
            let c = prev3 + next3;
            let idx = row_off + k;
            *data.get_unchecked_mut(idx) =
                (*data.get_unchecked(idx) as i32 - (((a << 3) + a - c + 16) >> 5)) as i16;
            k += 2;
        }
    }

    // ── Odd pass (prediction) ──────────────────────────────────────────────────

    if kmax < 1 {
        return;
    }

    {
        let p1 = *data.get_unchecked(row_off) as i32;
        let idx1 = row_off + 1;
        if 1 < kmax {
            let n1 = *data.get_unchecked(row_off + 2) as i32;
            *data.get_unchecked_mut(idx1) =
                (*data.get_unchecked(idx1) as i32 + ((p1 + n1 + 1) >> 1)) as i16;
        } else {
            *data.get_unchecked_mut(idx1) = (*data.get_unchecked(idx1) as i32 + p1) as i16;
        }
    }

    let odd_chunks = if kmax >= 20 {
        even_chunks.min((kmax - 20) / 16 + 1)
    } else {
        0
    };

    let mut pair1 = if odd_chunks > 0 {
        let raw = _mm256_loadu_si256(ptr as *const __m256i);
        let perm = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_shuffle_epi8(raw, deint_shuf));
        (
            _mm256_castsi256_si128(perm),
            _mm256_extracti128_si256::<1>(perm),
        )
    } else {
        (_mm_setzero_si128(), _mm_setzero_si128())
    };
    for chunk in 0..odd_chunks {
        let raw2 = _mm256_loadu_si256(ptr.add((chunk + 1) * 16) as *const __m256i);
        let perm2 =
            _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_shuffle_epi8(raw2, deint_shuf));
        let pair2 = (
            _mm256_castsi256_si128(perm2),
            _mm256_extracti128_si256::<1>(perm2),
        );

        let curr_odds = _mm_alignr_epi8::<2>(pair2.1, pair1.1);
        let p3_e = pair1.0;
        let p1_e = _mm_alignr_epi8::<2>(pair2.0, pair1.0);
        let n1_e = _mm_alignr_epi8::<4>(pair2.0, pair1.0);
        let n3_e = _mm_alignr_epi8::<6>(pair2.0, pair1.0);

        let co32 = _mm256_cvtepi16_epi32(curr_odds);
        let a = _mm256_add_epi32(_mm256_cvtepi16_epi32(p1_e), _mm256_cvtepi16_epi32(n1_e));
        let c = _mm256_add_epi32(_mm256_cvtepi16_epi32(p3_e), _mm256_cvtepi16_epi32(n3_e));
        let nine_a = _mm256_add_epi32(_mm256_slli_epi32::<3>(a), a);
        let delta = _mm256_srai_epi32::<4>(_mm256_sub_epi32(_mm256_add_epi32(nine_a, c8), c));
        let res32 = _mm256_add_epi32(co32, delta);

        let new_odds = _mm256_castsi256_si128(_mm256_permute4x64_epi64::<0b00_00_10_00>(
            _mm256_shuffle_epi8(res32, pack_shuf),
        ));

        let dst = ptr.add(chunk * 16 + 2) as *mut __m128i;
        _mm_storeu_si128(dst, _mm_unpacklo_epi16(p1_e, new_odds));
        _mm_storeu_si128(dst.add(1), _mm_unpackhi_epi16(p1_e, new_odds));
        pair1 = pair2;
    }

    if kmax >= 3 {
        let k_scalar = 3 + odd_chunks * 16;
        let mut prev1 = *data.get_unchecked(row_off + k_scalar - 3) as i32;
        let mut next1 = *data.get_unchecked(row_off + k_scalar - 1) as i32;
        let mut next3 = if k_scalar < kmax {
            *data.get_unchecked(row_off + k_scalar + 1) as i32
        } else {
            0
        };
        let mut k = k_scalar;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else {
                0
            };
            let idx = row_off + k;
            if k <= border {
                let a = prev1 + next1;
                let c = prev3 + next3;
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + (((a << 3) + a - c + 8) >> 4)) as i16;
            } else if k < kmax {
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + ((prev1 + next1 + 1) >> 1)) as i16;
            } else {
                *data.get_unchecked_mut(idx) = (*data.get_unchecked(idx) as i32 + prev1) as i16;
            }
            k += 2;
        }
    }
}

/// x86_64 baseline SSE2 horizontal row pass for s=1.
///
/// Pure SSE2 mirror of `row_pass_neon_s1_row` for non-AVX2 x86_64 CPUs and
/// `no_std` builds. Deinterleaves 16 i16 using 32-bit shifts + `_mm_packs_epi32`
/// and slides neighbors via `_mm_srli_si128` / `_mm_slli_si128` + `_mm_or_si128`.
///
/// # Safety
/// `data[row_off..row_off + width]` must be valid and `width >= 1`.
#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
pub(super) unsafe fn row_pass_sse2_s1_row(data: &mut [i16], row_off: usize, width: usize) {
    use core::arch::x86_64::*;

    let kmax = width - 1;
    let border = kmax.saturating_sub(3);
    let ptr = data.as_mut_ptr().add(row_off);

    let even_chunks = if width >= 32 { (width - 31) / 16 } else { 0 };

    #[inline(always)]
    unsafe fn load_deint(p: *const i16) -> (__m128i, __m128i) {
        let v0 = _mm_loadu_si128(p as *const __m128i);
        let v1 = _mm_loadu_si128(p.add(8) as *const __m128i);
        let e0 = _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(v0));
        let e1 = _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(v1));
        let o0 = _mm_srai_epi32::<16>(v0);
        let o1 = _mm_srai_epi32::<16>(v1);
        (_mm_packs_epi32(e0, e1), _mm_packs_epi32(o0, o1))
    }

    #[inline(always)]
    unsafe fn widen(v: __m128i) -> (__m128i, __m128i) {
        let lo = _mm_srai_epi32::<16>(_mm_unpacklo_epi16(v, v));
        let hi = _mm_srai_epi32::<16>(_mm_unpackhi_epi16(v, v));
        (lo, hi)
    }

    #[inline(always)]
    unsafe fn narrow_trunc(lo: __m128i, hi: __m128i) -> __m128i {
        let lo = _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(lo));
        let hi = _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(hi));
        _mm_packs_epi32(lo, hi)
    }

    let c16 = _mm_set1_epi32(16);
    let c8 = _mm_set1_epi32(8);

    // ── Even pass (lifting) ────────────────────────────────────────────────────

    let mut prev_odd = _mm_setzero_si128();
    let mut curr_pair = if even_chunks > 0 {
        load_deint(ptr as *const i16)
    } else {
        (_mm_setzero_si128(), _mm_setzero_si128())
    };

    for chunk in 0..even_chunks {
        let next_pair = load_deint(ptr.add((chunk + 1) * 16) as *const i16);
        let curr_even = curr_pair.0;
        let curr_odd = curr_pair.1;
        let next_odd = next_pair.1;

        let p1 = _mm_or_si128(
            _mm_srli_si128::<14>(prev_odd),
            _mm_slli_si128::<2>(curr_odd),
        );
        let n1 = curr_odd;
        let p3 = _mm_or_si128(
            _mm_srli_si128::<12>(prev_odd),
            _mm_slli_si128::<4>(curr_odd),
        );
        let n3 = _mm_or_si128(
            _mm_srli_si128::<2>(curr_odd),
            _mm_slli_si128::<14>(next_odd),
        );

        let (ce_lo, ce_hi) = widen(curr_even);
        let (p1_lo, p1_hi) = widen(p1);
        let (n1_lo, n1_hi) = widen(n1);
        let (p3_lo, p3_hi) = widen(p3);
        let (n3_lo, n3_hi) = widen(n3);

        macro_rules! lift4 {
            ($ce:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
                let a = _mm_add_epi32($p1, $n1);
                let c = _mm_add_epi32($p3, $n3);
                let nine_a = _mm_add_epi32(_mm_slli_epi32::<3>(a), a);
                let delta = _mm_srai_epi32::<5>(_mm_sub_epi32(_mm_add_epi32(nine_a, c16), c));
                _mm_sub_epi32($ce, delta)
            }};
        }

        let new_lo = lift4!(ce_lo, p1_lo, n1_lo, p3_lo, n3_lo);
        let new_hi = lift4!(ce_hi, p1_hi, n1_hi, p3_hi, n3_hi);
        let new_evens = narrow_trunc(new_lo, new_hi);

        let dst = ptr.add(chunk * 16) as *mut __m128i;
        _mm_storeu_si128(dst, _mm_unpacklo_epi16(new_evens, curr_odd));
        _mm_storeu_si128(dst.add(1), _mm_unpackhi_epi16(new_evens, curr_odd));

        prev_odd = curr_odd;
        curr_pair = next_pair;
    }

    {
        let k_start = even_chunks * 16;
        let mut prev1 = if even_chunks > 0 {
            _mm_extract_epi16::<6>(prev_odd) as i16 as i32
        } else {
            0
        };
        let mut next1 = if even_chunks > 0 {
            _mm_extract_epi16::<7>(prev_odd) as i16 as i32
        } else {
            0
        };
        let mut next3 = if k_start < kmax {
            *data.get_unchecked(row_off + k_start + 1) as i32
        } else {
            0
        };
        let mut k = k_start;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else if k == 2 || k == 4 {
                next1
            } else {
                0
            };
            let a = prev1 + next1;
            let c = prev3 + next3;
            let idx = row_off + k;
            *data.get_unchecked_mut(idx) =
                (*data.get_unchecked(idx) as i32 - (((a << 3) + a - c + 16) >> 5)) as i16;
            k += 2;
        }
    }

    // ── Odd pass (prediction) ──────────────────────────────────────────────────

    if kmax < 1 {
        return;
    }

    {
        let p1 = *data.get_unchecked(row_off) as i32;
        let idx1 = row_off + 1;
        if 1 < kmax {
            let n1 = *data.get_unchecked(row_off + 2) as i32;
            *data.get_unchecked_mut(idx1) =
                (*data.get_unchecked(idx1) as i32 + ((p1 + n1 + 1) >> 1)) as i16;
        } else {
            *data.get_unchecked_mut(idx1) = (*data.get_unchecked(idx1) as i32 + p1) as i16;
        }
    }

    let odd_chunks = if kmax >= 20 {
        even_chunks.min((kmax - 20) / 16 + 1)
    } else {
        0
    };

    let mut pair1 = if odd_chunks > 0 {
        load_deint(ptr as *const i16)
    } else {
        (_mm_setzero_si128(), _mm_setzero_si128())
    };
    for chunk in 0..odd_chunks {
        let pair2 = load_deint(ptr.add((chunk + 1) * 16) as *const i16);

        let curr_odds = _mm_or_si128(_mm_srli_si128::<2>(pair1.1), _mm_slli_si128::<14>(pair2.1));
        let p3_e = pair1.0;
        let p1_e = _mm_or_si128(_mm_srli_si128::<2>(pair1.0), _mm_slli_si128::<14>(pair2.0));
        let n1_e = _mm_or_si128(_mm_srli_si128::<4>(pair1.0), _mm_slli_si128::<12>(pair2.0));
        let n3_e = _mm_or_si128(_mm_srli_si128::<6>(pair1.0), _mm_slli_si128::<10>(pair2.0));

        let (co_lo, co_hi) = widen(curr_odds);
        let (p1_lo, p1_hi) = widen(p1_e);
        let (n1_lo, n1_hi) = widen(n1_e);
        let (p3_lo, p3_hi) = widen(p3_e);
        let (n3_lo, n3_hi) = widen(n3_e);

        macro_rules! predict4 {
            ($co:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
                let a = _mm_add_epi32($p1, $n1);
                let c = _mm_add_epi32($p3, $n3);
                let nine_a = _mm_add_epi32(_mm_slli_epi32::<3>(a), a);
                let delta = _mm_srai_epi32::<4>(_mm_sub_epi32(_mm_add_epi32(nine_a, c8), c));
                _mm_add_epi32($co, delta)
            }};
        }

        let new_lo = predict4!(co_lo, p1_lo, n1_lo, p3_lo, n3_lo);
        let new_hi = predict4!(co_hi, p1_hi, n1_hi, p3_hi, n3_hi);
        let new_odds = narrow_trunc(new_lo, new_hi);

        let dst = ptr.add(chunk * 16 + 2) as *mut __m128i;
        _mm_storeu_si128(dst, _mm_unpacklo_epi16(p1_e, new_odds));
        _mm_storeu_si128(dst.add(1), _mm_unpackhi_epi16(p1_e, new_odds));
        pair1 = pair2;
    }

    if kmax >= 3 {
        let k_scalar = 3 + odd_chunks * 16;
        let mut prev1 = *data.get_unchecked(row_off + k_scalar - 3) as i32;
        let mut next1 = *data.get_unchecked(row_off + k_scalar - 1) as i32;
        let mut next3 = if k_scalar < kmax {
            *data.get_unchecked(row_off + k_scalar + 1) as i32
        } else {
            0
        };
        let mut k = k_scalar;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else {
                0
            };
            let idx = row_off + k;
            if k <= border {
                let a = prev1 + next1;
                let c = prev3 + next3;
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + (((a << 3) + a - c + 8) >> 4)) as i16;
            } else if k < kmax {
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + ((prev1 + next1 + 1) >> 1)) as i16;
            } else {
                *data.get_unchecked_mut(idx) = (*data.get_unchecked(idx) as i32 + prev1) as i16;
            }
            k += 2;
        }
    }
}

/// WASM simd128 horizontal row pass for s=1.
///
/// Structural mirror of `row_pass_neon_s1_row` using `i16x8_shuffle` for
/// deinterleave, sliding-window neighbor extraction, and interleave.
///
/// # Safety
/// `data[row_off..row_off + width]` must be valid and `width >= 1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "simd128")]
pub(super) unsafe fn row_pass_simd128_s1_row(data: &mut [i16], row_off: usize, width: usize) {
    use core::arch::wasm32::*;

    let kmax = width - 1;
    let border = kmax.saturating_sub(3);
    let ptr = data.as_mut_ptr().add(row_off);

    let even_chunks = if width >= 32 { (width - 31) / 16 } else { 0 };

    #[inline(always)]
    unsafe fn load_deint(p: *const i16) -> (v128, v128) {
        let v0 = v128_load(p as *const v128);
        let v1 = v128_load(p.add(8) as *const v128);
        let evens = i16x8_shuffle::<0, 2, 4, 6, 8, 10, 12, 14>(v0, v1);
        let odds = i16x8_shuffle::<1, 3, 5, 7, 9, 11, 13, 15>(v0, v1);
        (evens, odds)
    }

    #[inline(always)]
    unsafe fn store_int(p: *mut i16, evens: v128, odds: v128) {
        let out0 = i16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(evens, odds);
        let out1 = i16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(evens, odds);
        v128_store(p as *mut v128, out0);
        v128_store(p.add(8) as *mut v128, out1);
    }

    let c16 = i32x4_splat(16);
    let c8 = i32x4_splat(8);

    // ── Even pass (lifting) ────────────────────────────────────────────────────

    let mut prev_odd = i16x8_splat(0);
    let mut curr_pair = if even_chunks > 0 {
        load_deint(ptr as *const i16)
    } else {
        (i16x8_splat(0), i16x8_splat(0))
    };

    for chunk in 0..even_chunks {
        let next_pair = load_deint(ptr.add((chunk + 1) * 16) as *const i16);
        let curr_even = curr_pair.0;
        let curr_odd = curr_pair.1;
        let next_odd = next_pair.1;

        let p1 = i16x8_shuffle::<7, 8, 9, 10, 11, 12, 13, 14>(prev_odd, curr_odd);
        let n1 = curr_odd;
        let p3 = i16x8_shuffle::<6, 7, 8, 9, 10, 11, 12, 13>(prev_odd, curr_odd);
        let n3 = i16x8_shuffle::<1, 2, 3, 4, 5, 6, 7, 8>(curr_odd, next_odd);

        macro_rules! lift4 {
            ($ce:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
                let a = i32x4_add($p1, $n1);
                let c = i32x4_add($p3, $n3);
                let nine_a = i32x4_add(i32x4_shl(a, 3), a);
                let delta = i32x4_shr(i32x4_sub(i32x4_add(nine_a, c16), c), 5);
                i32x4_sub($ce, delta)
            }};
        }

        let new_lo = lift4!(
            i32x4_extend_low_i16x8(curr_even),
            i32x4_extend_low_i16x8(p1),
            i32x4_extend_low_i16x8(n1),
            i32x4_extend_low_i16x8(p3),
            i32x4_extend_low_i16x8(n3)
        );
        let new_hi = lift4!(
            i32x4_extend_high_i16x8(curr_even),
            i32x4_extend_high_i16x8(p1),
            i32x4_extend_high_i16x8(n1),
            i32x4_extend_high_i16x8(p3),
            i32x4_extend_high_i16x8(n3)
        );
        let new_evens = i8x16_shuffle::<0, 1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21, 24, 25, 28, 29>(
            new_lo, new_hi,
        );

        store_int(ptr.add(chunk * 16), new_evens, curr_odd);

        prev_odd = curr_odd;
        curr_pair = next_pair;
    }

    {
        let k_start = even_chunks * 16;
        let mut prev1 = if even_chunks > 0 {
            i16x8_extract_lane::<6>(prev_odd) as i32
        } else {
            0
        };
        let mut next1 = if even_chunks > 0 {
            i16x8_extract_lane::<7>(prev_odd) as i32
        } else {
            0
        };
        let mut next3 = if k_start < kmax {
            *data.get_unchecked(row_off + k_start + 1) as i32
        } else {
            0
        };
        let mut k = k_start;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else if k == 2 || k == 4 {
                next1
            } else {
                0
            };
            let a = prev1 + next1;
            let c = prev3 + next3;
            let idx = row_off + k;
            *data.get_unchecked_mut(idx) =
                (*data.get_unchecked(idx) as i32 - (((a << 3) + a - c + 16) >> 5)) as i16;
            k += 2;
        }
    }

    // ── Odd pass (prediction) ──────────────────────────────────────────────────

    if kmax < 1 {
        return;
    }

    {
        let p1 = *data.get_unchecked(row_off) as i32;
        let idx1 = row_off + 1;
        if 1 < kmax {
            let n1 = *data.get_unchecked(row_off + 2) as i32;
            *data.get_unchecked_mut(idx1) =
                (*data.get_unchecked(idx1) as i32 + ((p1 + n1 + 1) >> 1)) as i16;
        } else {
            *data.get_unchecked_mut(idx1) = (*data.get_unchecked(idx1) as i32 + p1) as i16;
        }
    }

    let odd_chunks = if kmax >= 20 {
        even_chunks.min((kmax - 20) / 16 + 1)
    } else {
        0
    };

    let mut pair1 = if odd_chunks > 0 {
        load_deint(ptr as *const i16)
    } else {
        (i16x8_splat(0), i16x8_splat(0))
    };
    for chunk in 0..odd_chunks {
        let pair2 = load_deint(ptr.add((chunk + 1) * 16) as *const i16);

        let curr_odds = i16x8_shuffle::<1, 2, 3, 4, 5, 6, 7, 8>(pair1.1, pair2.1);
        let p3_e = pair1.0;
        let p1_e = i16x8_shuffle::<1, 2, 3, 4, 5, 6, 7, 8>(pair1.0, pair2.0);
        let n1_e = i16x8_shuffle::<2, 3, 4, 5, 6, 7, 8, 9>(pair1.0, pair2.0);
        let n3_e = i16x8_shuffle::<3, 4, 5, 6, 7, 8, 9, 10>(pair1.0, pair2.0);

        macro_rules! predict4 {
            ($co:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
                let a = i32x4_add($p1, $n1);
                let c = i32x4_add($p3, $n3);
                let nine_a = i32x4_add(i32x4_shl(a, 3), a);
                let delta = i32x4_shr(i32x4_sub(i32x4_add(nine_a, c8), c), 4);
                i32x4_add($co, delta)
            }};
        }

        let new_lo = predict4!(
            i32x4_extend_low_i16x8(curr_odds),
            i32x4_extend_low_i16x8(p1_e),
            i32x4_extend_low_i16x8(n1_e),
            i32x4_extend_low_i16x8(p3_e),
            i32x4_extend_low_i16x8(n3_e)
        );
        let new_hi = predict4!(
            i32x4_extend_high_i16x8(curr_odds),
            i32x4_extend_high_i16x8(p1_e),
            i32x4_extend_high_i16x8(n1_e),
            i32x4_extend_high_i16x8(p3_e),
            i32x4_extend_high_i16x8(n3_e)
        );
        let new_odds = i8x16_shuffle::<0, 1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21, 24, 25, 28, 29>(
            new_lo, new_hi,
        );

        store_int(ptr.add(chunk * 16 + 2), p1_e, new_odds);
        pair1 = pair2;
    }

    if kmax >= 3 {
        let k_scalar = 3 + odd_chunks * 16;
        let mut prev1 = *data.get_unchecked(row_off + k_scalar - 3) as i32;
        let mut next1 = *data.get_unchecked(row_off + k_scalar - 1) as i32;
        let mut next3 = if k_scalar < kmax {
            *data.get_unchecked(row_off + k_scalar + 1) as i32
        } else {
            0
        };
        let mut k = k_scalar;
        while k <= kmax {
            let prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                *data.get_unchecked(row_off + k + 3) as i32
            } else {
                0
            };
            let idx = row_off + k;
            if k <= border {
                let a = prev1 + next1;
                let c = prev3 + next3;
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + (((a << 3) + a - c + 8) >> 4)) as i16;
            } else if k < kmax {
                *data.get_unchecked_mut(idx) =
                    (*data.get_unchecked(idx) as i32 + ((prev1 + next1 + 1) >> 1)) as i16;
            } else {
                *data.get_unchecked_mut(idx) = (*data.get_unchecked(idx) as i32 + prev1) as i16;
            }
            k += 2;
        }
    }
}

/// Apply the row-direction wavelet pass for one resolution level.
///
/// When `use_simd` is `true` and `s == 1` (`sd == 0`), dedicated horizontal
/// SIMD row passes are used on AArch64 (NEON), x86_64 (AVX2 or SSE2), and
/// WASM (`simd128`), processing 16 contiguous samples per chunk instead of
/// 8-row strided scalar gather/scatter. For `s > 1`, the vertical
/// 8-rows-at-a-time `i32x8` path is used.
///
/// `s` — step between active samples (power of two); `sd = log2(s)`.
pub(crate) fn row_pass_inner(
    data: &mut [i16],
    width: usize,
    height: usize,
    stride: usize,
    s: usize,
    sd: usize,
    use_simd: bool,
) {
    // Horizontal SIMD paths for s=1: sequential per-row deinterleave instead
    // of strided 8-row scalar gather/scatter.
    if use_simd && s == 1 {
        #[cfg(target_arch = "aarch64")]
        {
            for row in 0..height {
                #[allow(unsafe_code)]
                unsafe {
                    row_pass_neon_s1_row(data, row * stride, width);
                }
            }
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            #[cfg(feature = "std")]
            if std::is_x86_feature_detected!("avx2") {
                for row in 0..height {
                    #[allow(unsafe_code)]
                    unsafe {
                        row_pass_avx2_s1_row(data, row * stride, width);
                    }
                }
                return;
            }
            for row in 0..height {
                #[allow(unsafe_code)]
                unsafe {
                    row_pass_sse2_s1_row(data, row * stride, width);
                }
            }
            return;
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            for row in 0..height {
                #[allow(unsafe_code)]
                unsafe {
                    row_pass_simd128_s1_row(data, row * stride, width);
                }
            }
            return;
        }
    }

    let kmax = (width - 1) >> sd;
    let border = kmax.saturating_sub(3);

    // ── SIMD path: 8 active rows at a time ───────────────────────────────────
    //
    // At s=1 the 8 rows are consecutive (o[i] = (row_base + i) * stride).
    // At s=2 they are spaced by 2  (o[i] = (row_base + i*2) * stride), etc.
    // Column accesses use `k << sd` so the logical k loop is unchanged.
    let simd_active = if use_simd { height / s / 8 * 8 } else { 0 };
    let simd_rows = simd_active * s;

    for group in 0..simd_active / 8 {
        let row_base = group * 8 * s;
        let o: [usize; 8] = core::array::from_fn(|i| (row_base + i * s) * stride);

        // — Lifting (even k) ——————————————————————————————————————————————————
        let mut prev1v = i32x8::splat(0);
        let mut next1v = i32x8::splat(0);
        let mut next3v = if kmax >= 1 {
            load_rows8(data, &o, 1 << sd)
        } else {
            i32x8::splat(0)
        };
        let mut prev3v: i32x8;
        let mut k = 0usize;
        while k <= kmax {
            prev3v = prev1v;
            prev1v = next1v;
            next1v = next3v;
            next3v = if k + 3 <= kmax {
                load_rows8(data, &o, (k + 3) << sd)
            } else if k == 2 || k == 4 {
                // DjVuLibre `filter_bh` keeps the previous a3 here.
                next1v
            } else {
                i32x8::splat(0)
            };
            let cur = load_rows8(data, &o, k << sd);
            store_rows8(
                data,
                &o,
                k << sd,
                lifting_even(cur, prev1v, next1v, prev3v, next3v),
            );
            k += 2;
        }

        // — Prediction (odd k) ————————————————————————————————————————————————
        if kmax >= 1 {
            let mut k = 1usize;
            prev1v = load_rows8(data, &o, (k - 1) << sd);
            if k < kmax {
                next1v = load_rows8(data, &o, (k + 1) << sd);
                let cur = load_rows8(data, &o, k << sd);
                store_rows8(data, &o, k << sd, predict_avg(cur, prev1v, next1v));
            } else {
                // k == kmax: boundary — only one odd sample, += prev
                let cur = load_rows8(data, &o, k << sd);
                store_rows8(data, &o, k << sd, cur + prev1v);
                next1v = i32x8::splat(0);
            }

            next3v = if kmax >= 4 {
                load_rows8(data, &o, (k + 3) << sd)
            } else {
                i32x8::splat(0)
            };

            k = 3;
            while k <= border {
                prev3v = prev1v;
                prev1v = next1v;
                next1v = next3v;
                next3v = load_rows8(data, &o, (k + 3) << sd);
                let cur = load_rows8(data, &o, k << sd);
                store_rows8(
                    data,
                    &o,
                    k << sd,
                    predict_inner(cur, prev1v, next1v, prev3v, next3v),
                );
                k += 2;
            }

            while k <= kmax {
                prev1v = next1v;
                next1v = next3v;
                next3v = i32x8::splat(0);
                let cur = load_rows8(data, &o, k << sd);
                if k < kmax {
                    store_rows8(data, &o, k << sd, predict_avg(cur, prev1v, next1v));
                } else {
                    store_rows8(data, &o, k << sd, cur + prev1v);
                }
                k += 2;
            }
        }
    }

    // ── Scalar path: remaining rows ───────────────────────────────────────────
    let scalar_start = simd_rows;
    for row in (scalar_start..height).step_by(s) {
        let off = row * stride;

        // Lifting (even samples)
        let mut prev1: i32 = 0;
        let mut next1: i32 = 0;
        let mut next3: i32 = if kmax >= 1 {
            data[off + (1 << sd)] as i32
        } else {
            0
        };
        let mut prev3: i32;
        let mut k = 0usize;
        while k <= kmax {
            prev3 = prev1;
            prev1 = next1;
            next1 = next3;
            next3 = if k + 3 <= kmax {
                data[off + ((k + 3) << sd)] as i32
            } else if k == 2 || k == 4 {
                // DjVuLibre `filter_bh` keeps the previous a3 here.
                next1
            } else {
                0
            };
            let a = prev1 + next1;
            let c = prev3 + next3;
            let idx = off + (k << sd);
            data[idx] = (data[idx] as i32 - (((a << 3) + a - c + 16) >> 5)) as i16;
            k += 2;
        }

        // Prediction (odd samples)
        if kmax >= 1 {
            let mut k = 1usize;
            prev1 = data[off + ((k - 1) << sd)] as i32;
            if k < kmax {
                next1 = data[off + ((k + 1) << sd)] as i32;
                let idx = off + (k << sd);
                data[idx] = (data[idx] as i32 + ((prev1 + next1 + 1) >> 1)) as i16;
            } else {
                let idx = off + (k << sd);
                data[idx] = (data[idx] as i32 + prev1) as i16;
            }

            next3 = if kmax >= 4 {
                data[off + ((k + 3) << sd)] as i32
            } else {
                0
            };

            k = 3;
            while k <= border {
                prev3 = prev1;
                prev1 = next1;
                next1 = next3;
                next3 = data[off + ((k + 3) << sd)] as i32;
                let a = prev1 + next1;
                let idx = off + (k << sd);
                data[idx] = (data[idx] as i32 + (((a << 3) + a - (prev3 + next3) + 8) >> 4)) as i16;
                k += 2;
            }

            while k <= kmax {
                prev1 = next1;
                next1 = next3;
                next3 = 0;
                let idx = off + (k << sd);
                if k < kmax {
                    data[idx] = (data[idx] as i32 + ((prev1 + next1 + 1) >> 1)) as i16;
                } else {
                    data[idx] = (data[idx] as i32 + prev1) as i16;
                }
                k += 2;
            }
        }
    }
}

/// Number of logical rows per vertical tile band in the allocation-free column
/// pass. Must be even (256 logical rows = 128 even + 128 odd). At s=1, 256 rows
/// across a 32-column cache-line tile occupy 16 KB, staying hot in L1.
const COL_ROW_BAND: usize = 256;

/// Number of columns per horizontal tile in the SIMD column pass (32 columns =
/// 64 bytes = 1 cache line at s=1, processed as four 8-column SIMD strips).
const COL_TILE_SIMD: usize = 32;

/// Generates the allocation-free, row-banded, register-carried column pass body.
///
/// In the even pass only even logical rows are written (odd rows remain untouched
/// in `data`), and in the odd pass only odd logical rows are written (even rows
/// remain untouched in `data`). Carrying `(vp3, vp1, vn1)` in registers across
/// vertical strips eliminates the three `Vec<i32>` state buffers (`st0/st1/st2`)
/// and cuts inner-loop memory traffic from 9 ops to 3 ops per 8 columns.
macro_rules! col_pass_body {
    (
        data = $data:expr,
        width = $width:expr,
        height = $height:expr,
        stride = $stride:expr,
        s = $s:expr,
        sd = $sd:expr,
        use_simd = $use_simd:expr,
        zero = $zero:expr,
        load = $load:ident,
        store = $store:ident,
        lift = $lift:ident,
        predict_inner = $predict_inner:ident,
        predict_avg = $predict_avg:ident,
        add = $add:ident
    ) => {{
        let kmax = ($height - 1) >> $sd;
        let border = kmax.saturating_sub(3);
        let num_cols = $width.div_ceil($s);
        let simd_cols = if $use_simd { (num_cols / 8) * 8 } else { 0 };
        let row_step = $stride << $sd;

        // ── Lifting (even logical rows: k = 0, 2, 4, ..., <= kmax) ───────────
        {
            let mut band_start = 0usize;
            while band_start <= kmax {
                let band_end = (band_start + COL_ROW_BAND - 2).min(kmax);
                let mut col_tile = 0usize;
                while col_tile < simd_cols {
                    let tile_end = (col_tile + COL_TILE_SIMD).min(simd_cols);
                    let mut ci = col_tile;
                    while ci < tile_end {
                        let col_off = ci * $s;
                        let mut vp3 = if band_start >= 3 {
                            $load($data, (band_start - 3) * row_step + col_off, $s)
                        } else {
                            $zero
                        };
                        let mut vp1 = if band_start >= 1 {
                            $load($data, (band_start - 1) * row_step + col_off, $s)
                        } else {
                            $zero
                        };
                        let mut vn1 = if band_start < kmax {
                            $load($data, (band_start + 1) * row_step + col_off, $s)
                        } else {
                            $zero
                        };
                        let mut k = band_start;
                        if kmax >= 3 {
                            let main_end = band_end.min(kmax - 3);
                            while k <= main_end {
                                let k_off = k * row_step + col_off;
                                let vn3 = $load($data, (k + 3) * row_step + col_off, $s);
                                let cur = $load($data, k_off, $s);
                                $store($data, k_off, $s, $lift(cur, vp1, vn1, vp3, vn3));
                                vp3 = vp1;
                                vp1 = vn1;
                                vn1 = vn3;
                                k += 2;
                            }
                        }
                        while k <= band_end {
                            let k_off = k * row_step + col_off;
                            let cur = $load($data, k_off, $s);
                            $store($data, k_off, $s, $lift(cur, vp1, vn1, vp3, $zero));
                            vp3 = vp1;
                            vp1 = vn1;
                            vn1 = $zero;
                            k += 2;
                        }
                        ci += 8;
                    }
                    col_tile += COL_TILE_SIMD;
                }

                for ci in simd_cols..num_cols {
                    let col_off = ci * $s;
                    let mut p3 = if band_start >= 3 {
                        $data[(band_start - 3) * row_step + col_off] as i32
                    } else {
                        0
                    };
                    let mut p1 = if band_start >= 1 {
                        $data[(band_start - 1) * row_step + col_off] as i32
                    } else {
                        0
                    };
                    let mut n1 = if band_start < kmax {
                        $data[(band_start + 1) * row_step + col_off] as i32
                    } else {
                        0
                    };
                    let mut k = band_start;
                    if kmax >= 3 {
                        let main_end = band_end.min(kmax - 3);
                        while k <= main_end {
                            let k_off = k * row_step + col_off;
                            let n3 = $data[(k + 3) * row_step + col_off] as i32;
                            let a = p1 + n1;
                            $data[k_off] =
                                ($data[k_off] as i32 - (((a << 3) + a - (p3 + n3) + 16) >> 5))
                                    as i16;
                            p3 = p1;
                            p1 = n1;
                            n1 = n3;
                            k += 2;
                        }
                    }
                    while k <= band_end {
                        let k_off = k * row_step + col_off;
                        let a = p1 + n1;
                        $data[k_off] =
                            ($data[k_off] as i32 - (((a << 3) + a - p3 + 16) >> 5)) as i16;
                        p3 = p1;
                        p1 = n1;
                        n1 = 0;
                        k += 2;
                    }
                }

                band_start += COL_ROW_BAND;
            }
        }

        // ── Prediction (odd logical rows: k = 1, 3, 5, ..., <= kmax) ─────────
        if kmax >= 1 {
            // k = 1 boundary row
            {
                let k_off = row_step;
                if 2 <= kmax {
                    let kp1_off = 2 * row_step;
                    let mut ci = 0usize;
                    while ci < simd_cols {
                        let col_off = ci * $s;
                        let vp = $load($data, col_off, $s);
                        let vn = $load($data, kp1_off + col_off, $s);
                        let cur = $load($data, k_off + col_off, $s);
                        $store($data, k_off + col_off, $s, $predict_avg(cur, vp, vn));
                        ci += 8;
                    }
                    while ci < num_cols {
                        let col_off = ci * $s;
                        let p = $data[col_off] as i32;
                        let n = $data[kp1_off + col_off] as i32;
                        let idx = k_off + col_off;
                        $data[idx] = ($data[idx] as i32 + ((p + n + 1) >> 1)) as i16;
                        ci += 1;
                    }
                } else {
                    let mut ci = 0usize;
                    while ci < simd_cols {
                        let col_off = ci * $s;
                        let vp = $load($data, col_off, $s);
                        let cur = $load($data, k_off + col_off, $s);
                        $store($data, k_off + col_off, $s, $add(cur, vp));
                        ci += 8;
                    }
                    while ci < num_cols {
                        let col_off = ci * $s;
                        let p = $data[col_off] as i32;
                        let idx = k_off + col_off;
                        $data[idx] = ($data[idx] as i32 + p) as i16;
                        ci += 1;
                    }
                }
            }

            // Inner odd rows: k = 3, 5, ..., <= border (only when kmax >= 6)
            if kmax >= 6 {
                let mut band_start = 3usize;
                while band_start <= border {
                    let band_end = (band_start + COL_ROW_BAND - 2).min(border);
                    let mut col_tile = 0usize;
                    while col_tile < simd_cols {
                        let tile_end = (col_tile + COL_TILE_SIMD).min(simd_cols);
                        let mut ci = col_tile;
                        while ci < tile_end {
                            let col_off = ci * $s;
                            let mut vp3 = $load($data, (band_start - 3) * row_step + col_off, $s);
                            let mut vp1 = $load($data, (band_start - 1) * row_step + col_off, $s);
                            let mut vn1 = $load($data, (band_start + 1) * row_step + col_off, $s);
                            let mut k = band_start;
                            while k <= band_end {
                                let k_off = k * row_step + col_off;
                                let vn3 = $load($data, (k + 3) * row_step + col_off, $s);
                                let cur = $load($data, k_off, $s);
                                $store($data, k_off, $s, $predict_inner(cur, vp1, vn1, vp3, vn3));
                                vp3 = vp1;
                                vp1 = vn1;
                                vn1 = vn3;
                                k += 2;
                            }
                            ci += 8;
                        }
                        col_tile += COL_TILE_SIMD;
                    }

                    for ci in simd_cols..num_cols {
                        let col_off = ci * $s;
                        let mut p3 = $data[(band_start - 3) * row_step + col_off] as i32;
                        let mut p1 = $data[(band_start - 1) * row_step + col_off] as i32;
                        let mut n1 = $data[(band_start + 1) * row_step + col_off] as i32;
                        let mut k = band_start;
                        while k <= band_end {
                            let k_off = k * row_step + col_off;
                            let n3 = $data[(k + 3) * row_step + col_off] as i32;
                            let a = p1 + n1;
                            $data[k_off] =
                                ($data[k_off] as i32 + (((a << 3) + a - (p3 + n3) + 8) >> 4))
                                    as i16;
                            p3 = p1;
                            p1 = n1;
                            n1 = n3;
                            k += 2;
                        }
                    }

                    band_start += COL_ROW_BAND;
                }
            }

            // Odd tail rows: first odd k >= 3 and > border, up to <= kmax (at most 2 rows)
            let mut k = ((border + 1) | 1).max(3);
            while k <= kmax {
                let km1_off = (k - 1) * row_step;
                let k_off = k * row_step;
                if k < kmax {
                    let kp1_off = (k + 1) * row_step;
                    let mut ci = 0usize;
                    while ci < simd_cols {
                        let col_off = ci * $s;
                        let vp = $load($data, km1_off + col_off, $s);
                        let vn = $load($data, kp1_off + col_off, $s);
                        let cur = $load($data, k_off + col_off, $s);
                        $store($data, k_off + col_off, $s, $predict_avg(cur, vp, vn));
                        ci += 8;
                    }
                    while ci < num_cols {
                        let col_off = ci * $s;
                        let p = $data[km1_off + col_off] as i32;
                        let n = $data[kp1_off + col_off] as i32;
                        let idx = k_off + col_off;
                        $data[idx] = ($data[idx] as i32 + ((p + n + 1) >> 1)) as i16;
                        ci += 1;
                    }
                } else {
                    let mut ci = 0usize;
                    while ci < simd_cols {
                        let col_off = ci * $s;
                        let vp = $load($data, km1_off + col_off, $s);
                        let cur = $load($data, k_off + col_off, $s);
                        $store($data, k_off + col_off, $s, $add(cur, vp));
                        ci += 8;
                    }
                    while ci < num_cols {
                        let col_off = ci * $s;
                        let p = $data[km1_off + col_off] as i32;
                        let idx = k_off + col_off;
                        $data[idx] = ($data[idx] as i32 + p) as i16;
                        ci += 1;
                    }
                }
                k += 2;
            }
        }
    }};
}

#[inline(always)]
fn add_wide(a: i32x8, b: i32x8) -> i32x8 {
    a + b
}

/// Horizontal column strip width for the fused `s == 1` SIMD column passes
/// (512 `i16` = 1 KiB per row; 10 active rows across lifting + prediction stay
/// within 10 KiB in L1d).
#[cfg(any(target_arch = "aarch64", all(target_arch = "x86_64", feature = "std")))]
const COL_S1_STRIP: usize = 512;

/// Scalar column-pass tail for stride `s` covering remainder active columns
/// `col_start..num_cols`.
#[cfg(any(target_arch = "aarch64", all(target_arch = "x86_64", feature = "std")))]
fn col_pass_s_scalar_cols(
    data: &mut [i16],
    col_start: usize,
    num_cols: usize,
    kmax: usize,
    row_step: usize,
    s: usize,
) {
    let border = kmax.saturating_sub(3);

    // Lifting (even logical rows)
    for ci in col_start..num_cols {
        let col = ci * s;
        let mut p3 = 0i32;
        let mut p1 = 0i32;
        let mut n1 = if kmax >= 1 {
            data[row_step + col] as i32
        } else {
            0
        };
        let mut k = 0usize;
        if kmax >= 3 {
            let main_end = kmax - 3;
            while k <= main_end {
                let k_off = k * row_step + col;
                let n3 = data[(k + 3) * row_step + col] as i32;
                let a = p1 + n1;
                data[k_off] = (data[k_off] as i32 - (((a << 3) + a - (p3 + n3) + 16) >> 5)) as i16;
                p3 = p1;
                p1 = n1;
                n1 = n3;
                k += 2;
            }
        }
        while k <= kmax {
            let k_off = k * row_step + col;
            let a = p1 + n1;
            data[k_off] = (data[k_off] as i32 - (((a << 3) + a - p3 + 16) >> 5)) as i16;
            p3 = p1;
            p1 = n1;
            n1 = 0;
            k += 2;
        }
    }

    // Prediction (odd logical rows)
    if kmax < 1 {
        return;
    }
    for ci in col_start..num_cols {
        let col = ci * s;
        let p0 = data[col] as i32;
        if 2 <= kmax {
            let n2 = data[2 * row_step + col] as i32;
            let idx = row_step + col;
            data[idx] = (data[idx] as i32 + ((p0 + n2 + 1) >> 1)) as i16;
        } else {
            let idx = row_step + col;
            data[idx] = (data[idx] as i32 + p0) as i16;
        }
        if kmax >= 6 {
            let mut p3 = data[col] as i32;
            let mut p1 = data[2 * row_step + col] as i32;
            let mut n1 = data[4 * row_step + col] as i32;
            let mut k = 3usize;
            while k <= border {
                let k_off = k * row_step + col;
                let n3 = data[(k + 3) * row_step + col] as i32;
                let a = p1 + n1;
                data[k_off] = (data[k_off] as i32 + (((a << 3) + a - (p3 + n3) + 8) >> 4)) as i16;
                p3 = p1;
                p1 = n1;
                n1 = n3;
                k += 2;
            }
        }
        let mut k = ((border + 1) | 1).max(3);
        while k <= kmax {
            let k_off = k * row_step + col;
            let p = data[(k - 1) * row_step + col] as i32;
            if k < kmax {
                let n = data[(k + 1) * row_step + col] as i32;
                data[k_off] = (data[k_off] as i32 + ((p + n + 1) >> 1)) as i16;
            } else {
                data[k_off] = (data[k_off] as i32 + p) as i16;
            }
            k += 2;
        }
    }
}

/// AArch64 NEON fused wavefront column pass for `s == 1`.
///
/// Tiles columns in L1-resident horizontal strips (`COL_S1_STRIP` = 512 `i16` =
/// 1 KiB per row) and fuses Lifting of even row `k` with Prediction of odd row
/// `k - 3` in the steady state (`6 <= k <= kmax - 3`). Every interior row is
/// streamed sequentially in 16-byte NEON chunks and read/written from RAM/L2
/// once for the entire column pass instead of twice with 20+ KiB vertical strides.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
pub(super) unsafe fn col_pass_s1_neon(
    data: &mut [i16],
    width: usize,
    height: usize,
    stride: usize,
) {
    use core::arch::aarch64::*;

    if width == 0 || height == 0 {
        return;
    }
    assert!(stride >= width);
    assert!(data.len() >= (height - 1) * stride + width);

    let kmax = height - 1;
    let border = kmax.saturating_sub(3);
    let simd_cols = width & !7;
    let ptr = data.as_mut_ptr();

    let c16 = vdupq_n_s32(16);
    let c8 = vdupq_n_s32(8);
    let c1 = vdupq_n_s32(1);

    macro_rules! lift4 {
        ($cur:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
            let a = vaddq_s32($p1, $n1);
            let c = vaddq_s32($p3, $n3);
            let nine_a = vaddq_s32(vshlq_n_s32::<3>(a), a);
            let delta = vshrq_n_s32::<5>(vsubq_s32(vaddq_s32(nine_a, c16), c));
            vsubq_s32($cur, delta)
        }};
    }

    macro_rules! predict4 {
        ($cur:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
            let a = vaddq_s32($p1, $n1);
            let c = vaddq_s32($p3, $n3);
            let nine_a = vaddq_s32(vshlq_n_s32::<3>(a), a);
            let delta = vshrq_n_s32::<4>(vsubq_s32(vaddq_s32(nine_a, c8), c));
            vaddq_s32($cur, delta)
        }};
    }

    #[inline(always)]
    unsafe fn load_opt(
        ptr: *const i16,
        stride: usize,
        row: Option<usize>,
        c: usize,
    ) -> core::arch::aarch64::int16x8_t {
        use core::arch::aarch64::*;
        match row {
            Some(r) => vld1q_s16(ptr.add(r * stride + c)),
            None => vdupq_n_s16(0),
        }
    }

    let lift_boundary = |col_start: usize, col_end: usize, k: usize| {
        let r_p3 = (k >= 3).then(|| k - 3);
        let r_p1 = (k >= 1).then(|| k - 1);
        let r_n1 = (k + 1 <= kmax).then_some(k + 1);
        let r_n3 = (k + 3 <= kmax).then_some(k + 3);
        let row_k = ptr.add(k * stride);
        let mut c = col_start;
        while c < col_end {
            let cur = vld1q_s16(row_k.add(c));
            let p3 = load_opt(ptr, stride, r_p3, c);
            let p1 = load_opt(ptr, stride, r_p1, c);
            let n1 = load_opt(ptr, stride, r_n1, c);
            let n3 = load_opt(ptr, stride, r_n3, c);
            let lo = lift4!(
                vmovl_s16(vget_low_s16(cur)),
                vmovl_s16(vget_low_s16(p1)),
                vmovl_s16(vget_low_s16(n1)),
                vmovl_s16(vget_low_s16(p3)),
                vmovl_s16(vget_low_s16(n3))
            );
            let hi = lift4!(
                vmovl_high_s16(cur),
                vmovl_high_s16(p1),
                vmovl_high_s16(n1),
                vmovl_high_s16(p3),
                vmovl_high_s16(n3)
            );
            vst1q_s16(row_k.add(c), vcombine_s16(vmovn_s32(lo), vmovn_s32(hi)));
            c += 8;
        }
    };

    let predict_inner_row = |col_start: usize, col_end: usize, ko: usize| {
        let r_m3 = ptr.add((ko - 3) * stride) as *const i16;
        let r_m1 = ptr.add((ko - 1) * stride) as *const i16;
        let r_0 = ptr.add(ko * stride);
        let r_p1 = ptr.add((ko + 1) * stride) as *const i16;
        let r_p3 = ptr.add((ko + 3) * stride) as *const i16;
        let mut c = col_start;
        while c < col_end {
            let cur = vld1q_s16(r_0.add(c));
            let p3 = vld1q_s16(r_m3.add(c));
            let p1 = vld1q_s16(r_m1.add(c));
            let n1 = vld1q_s16(r_p1.add(c));
            let n3 = vld1q_s16(r_p3.add(c));
            let lo = predict4!(
                vmovl_s16(vget_low_s16(cur)),
                vmovl_s16(vget_low_s16(p1)),
                vmovl_s16(vget_low_s16(n1)),
                vmovl_s16(vget_low_s16(p3)),
                vmovl_s16(vget_low_s16(n3))
            );
            let hi = predict4!(
                vmovl_high_s16(cur),
                vmovl_high_s16(p1),
                vmovl_high_s16(n1),
                vmovl_high_s16(p3),
                vmovl_high_s16(n3)
            );
            vst1q_s16(r_0.add(c), vcombine_s16(vmovn_s32(lo), vmovn_s32(hi)));
            c += 8;
        }
    };

    let predict_avg_row = |col_start: usize, col_end: usize, ko: usize, rp: usize, rn: usize| {
        let r_p = ptr.add(rp * stride) as *const i16;
        let r_0 = ptr.add(ko * stride);
        let r_n = ptr.add(rn * stride) as *const i16;
        let mut c = col_start;
        while c < col_end {
            let cur = vld1q_s16(r_0.add(c));
            let p = vld1q_s16(r_p.add(c));
            let n = vld1q_s16(r_n.add(c));
            let lo = vaddq_s32(
                vmovl_s16(vget_low_s16(cur)),
                vshrq_n_s32::<1>(vaddq_s32(
                    vaddq_s32(vmovl_s16(vget_low_s16(p)), vmovl_s16(vget_low_s16(n))),
                    c1,
                )),
            );
            let hi = vaddq_s32(
                vmovl_high_s16(cur),
                vshrq_n_s32::<1>(vaddq_s32(
                    vaddq_s32(vmovl_high_s16(p), vmovl_high_s16(n)),
                    c1,
                )),
            );
            vst1q_s16(r_0.add(c), vcombine_s16(vmovn_s32(lo), vmovn_s32(hi)));
            c += 8;
        }
    };

    let predict_copy_row = |col_start: usize, col_end: usize, ko: usize, rp: usize| {
        let r_p = ptr.add(rp * stride) as *const i16;
        let r_0 = ptr.add(ko * stride);
        let mut c = col_start;
        while c < col_end {
            let cur = vld1q_s16(r_0.add(c));
            let p = vld1q_s16(r_p.add(c));
            // Wrapping 16-bit addition matches `(cur as i32 + p as i32) as i16`.
            vst1q_s16(r_0.add(c), vaddq_s16(cur, p));
            c += 8;
        }
    };

    let mut col_start = 0usize;
    while col_start < simd_cols {
        let col_end = (col_start + COL_S1_STRIP).min(simd_cols);
        let mut next_odd = 1usize;

        for k in [0usize, 2, 4] {
            if k > kmax {
                break;
            }
            lift_boundary(col_start, col_end, k);
            if k == 4 {
                predict_avg_row(col_start, col_end, 1, 0, 2);
                next_odd = 3;
            }
        }

        // Steady state: fuse lifting of even row `k` with prediction of odd row
        // `k - 3`, keeping `row[k - 3]` and narrowed `row[k]` live in registers.
        let mut k = 6usize;
        while k + 3 <= kmax {
            let e_m6 = ptr.add((k - 6) * stride) as *const i16;
            let e_m4 = ptr.add((k - 4) * stride) as *const i16;
            let o_m3 = ptr.add((k - 3) * stride);
            let e_m2 = ptr.add((k - 2) * stride) as *const i16;
            let o_m1 = ptr.add((k - 1) * stride) as *const i16;
            let e_0 = ptr.add(k * stride);
            let o_p1 = ptr.add((k + 1) * stride) as *const i16;
            let o_p3 = ptr.add((k + 3) * stride) as *const i16;

            let mut c = col_start;
            while c < col_end {
                let cur_e = vld1q_s16(e_0.add(c));
                let vp3 = vld1q_s16(o_m3.add(c));
                let vp1 = vld1q_s16(o_m1.add(c));
                let vn1 = vld1q_s16(o_p1.add(c));
                let vn3 = vld1q_s16(o_p3.add(c));

                let vp3_lo = vmovl_s16(vget_low_s16(vp3));
                let vp3_hi = vmovl_high_s16(vp3);

                let new_e_lo = lift4!(
                    vmovl_s16(vget_low_s16(cur_e)),
                    vmovl_s16(vget_low_s16(vp1)),
                    vmovl_s16(vget_low_s16(vn1)),
                    vp3_lo,
                    vmovl_s16(vget_low_s16(vn3))
                );
                let new_e_hi = lift4!(
                    vmovl_high_s16(cur_e),
                    vmovl_high_s16(vp1),
                    vmovl_high_s16(vn1),
                    vp3_hi,
                    vmovl_high_s16(vn3)
                );
                let new_e_16 = vcombine_s16(vmovn_s32(new_e_lo), vmovn_s32(new_e_hi));
                vst1q_s16(e_0.add(c), new_e_16);

                let ep3 = vld1q_s16(e_m6.add(c));
                let ep1 = vld1q_s16(e_m4.add(c));
                let en1 = vld1q_s16(e_m2.add(c));
                // Widen the narrowed i16 so extreme wraparound matches reloading e_0.
                let new_o_lo = predict4!(
                    vp3_lo,
                    vmovl_s16(vget_low_s16(ep1)),
                    vmovl_s16(vget_low_s16(en1)),
                    vmovl_s16(vget_low_s16(ep3)),
                    vmovl_s16(vget_low_s16(new_e_16))
                );
                let new_o_hi = predict4!(
                    vp3_hi,
                    vmovl_high_s16(ep1),
                    vmovl_high_s16(en1),
                    vmovl_high_s16(ep3),
                    vmovl_high_s16(new_e_16)
                );
                vst1q_s16(
                    o_m3.add(c),
                    vcombine_s16(vmovn_s32(new_o_lo), vmovn_s32(new_o_hi)),
                );
                c += 8;
            }
            next_odd = k - 1;
            k += 2;
        }

        // Remaining boundary even rows (at most 2).
        while k <= kmax {
            lift_boundary(col_start, col_end, k);
            k += 2;
        }

        // Remaining odd rows (all even rows are now lifted).
        while next_odd <= kmax {
            let ko = next_odd;
            if ko == 1 {
                if 2 <= kmax {
                    predict_avg_row(col_start, col_end, 1, 0, 2);
                } else {
                    predict_copy_row(col_start, col_end, 1, 0);
                }
            } else if ko <= border {
                predict_inner_row(col_start, col_end, ko);
            } else if ko < kmax {
                predict_avg_row(col_start, col_end, ko, ko - 1, ko + 1);
            } else {
                predict_copy_row(col_start, col_end, ko, ko - 1);
            }
            next_odd += 2;
        }

        col_start = col_end;
    }

    if simd_cols < width {
        col_pass_s_scalar_cols(data, simd_cols, width, kmax, stride, 1);
    }
}

/// AArch64 NEON fused wavefront column pass for `s == 2`.
///
/// Uses `vld2q_s16` / `vst2q_s16` to load and store 8 active even columns
/// together with their unchanged odd neighbors in a single vector store,
/// eliminating both the 8 scalar `str h` stores and the multi-MB vertical cache
/// strides of the generic `col_pass_body!`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "neon")]
pub(super) unsafe fn col_pass_s2_neon(
    data: &mut [i16],
    width: usize,
    height: usize,
    stride: usize,
) {
    use core::arch::aarch64::*;

    if width == 0 || height == 0 {
        return;
    }
    assert!(stride >= width);
    assert!(data.len() >= (height - 1) * stride + width);

    let kmax = (height - 1) >> 1;
    let border = kmax.saturating_sub(3);
    let num_cols = width.div_ceil(2);
    // Each `vld2q_s16` / `vst2q_s16` spans 16 physical `i16`s (`[2*c .. 2*c+16)`),
    // so require `2 * simd_cols <= width` to stay strictly within `0..width`.
    let simd_cols = (width / 16) * 8;
    let row_step = stride << 1;
    let ptr = data.as_mut_ptr();
    const COL_S2_STRIP: usize = 256;

    let c16 = vdupq_n_s32(16);
    let c8 = vdupq_n_s32(8);
    let c1 = vdupq_n_s32(1);

    macro_rules! lift4 {
        ($cur:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
            let a = vaddq_s32($p1, $n1);
            let c = vaddq_s32($p3, $n3);
            let nine_a = vaddq_s32(vshlq_n_s32::<3>(a), a);
            let delta = vshrq_n_s32::<5>(vsubq_s32(vaddq_s32(nine_a, c16), c));
            vsubq_s32($cur, delta)
        }};
    }

    macro_rules! predict4 {
        ($cur:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
            let a = vaddq_s32($p1, $n1);
            let c = vaddq_s32($p3, $n3);
            let nine_a = vaddq_s32(vshlq_n_s32::<3>(a), a);
            let delta = vshrq_n_s32::<4>(vsubq_s32(vaddq_s32(nine_a, c8), c));
            vaddq_s32($cur, delta)
        }};
    }

    #[inline(always)]
    unsafe fn load_opt_s2(
        ptr: *const i16,
        row_step: usize,
        row: Option<usize>,
        phys_c: usize,
    ) -> core::arch::aarch64::int16x8_t {
        use core::arch::aarch64::*;
        match row {
            Some(r) => vld2q_s16(ptr.add(r * row_step + phys_c)).0,
            None => vdupq_n_s16(0),
        }
    }

    let lift_boundary = |col_start: usize, col_end: usize, k: usize| {
        let r_p3 = (k >= 3).then(|| k - 3);
        let r_p1 = (k >= 1).then(|| k - 1);
        let r_n1 = (k + 1 <= kmax).then_some(k + 1);
        let r_n3 = (k + 3 <= kmax).then_some(k + 3);
        let row_k = ptr.add(k * row_step);
        let mut c = col_start;
        while c < col_end {
            let pc = c << 1;
            let cur_pair = vld2q_s16(row_k.add(pc));
            let cur = cur_pair.0;
            let p3 = load_opt_s2(ptr, row_step, r_p3, pc);
            let p1 = load_opt_s2(ptr, row_step, r_p1, pc);
            let n1 = load_opt_s2(ptr, row_step, r_n1, pc);
            let n3 = load_opt_s2(ptr, row_step, r_n3, pc);
            let lo = lift4!(
                vmovl_s16(vget_low_s16(cur)),
                vmovl_s16(vget_low_s16(p1)),
                vmovl_s16(vget_low_s16(n1)),
                vmovl_s16(vget_low_s16(p3)),
                vmovl_s16(vget_low_s16(n3))
            );
            let hi = lift4!(
                vmovl_high_s16(cur),
                vmovl_high_s16(p1),
                vmovl_high_s16(n1),
                vmovl_high_s16(p3),
                vmovl_high_s16(n3)
            );
            let out = vcombine_s16(vmovn_s32(lo), vmovn_s32(hi));
            vst2q_s16(row_k.add(pc), int16x8x2_t(out, cur_pair.1));
            c += 8;
        }
    };

    let predict_inner_row = |col_start: usize, col_end: usize, ko: usize| {
        let r_m3 = ptr.add((ko - 3) * row_step) as *const i16;
        let r_m1 = ptr.add((ko - 1) * row_step) as *const i16;
        let r_0 = ptr.add(ko * row_step);
        let r_p1 = ptr.add((ko + 1) * row_step) as *const i16;
        let r_p3 = ptr.add((ko + 3) * row_step) as *const i16;
        let mut c = col_start;
        while c < col_end {
            let pc = c << 1;
            let cur_pair = vld2q_s16(r_0.add(pc));
            let cur = cur_pair.0;
            let p3 = vld2q_s16(r_m3.add(pc)).0;
            let p1 = vld2q_s16(r_m1.add(pc)).0;
            let n1 = vld2q_s16(r_p1.add(pc)).0;
            let n3 = vld2q_s16(r_p3.add(pc)).0;
            let lo = predict4!(
                vmovl_s16(vget_low_s16(cur)),
                vmovl_s16(vget_low_s16(p1)),
                vmovl_s16(vget_low_s16(n1)),
                vmovl_s16(vget_low_s16(p3)),
                vmovl_s16(vget_low_s16(n3))
            );
            let hi = predict4!(
                vmovl_high_s16(cur),
                vmovl_high_s16(p1),
                vmovl_high_s16(n1),
                vmovl_high_s16(p3),
                vmovl_high_s16(n3)
            );
            let out = vcombine_s16(vmovn_s32(lo), vmovn_s32(hi));
            vst2q_s16(r_0.add(pc), int16x8x2_t(out, cur_pair.1));
            c += 8;
        }
    };

    let predict_avg_row = |col_start: usize, col_end: usize, ko: usize, rp: usize, rn: usize| {
        let r_p = ptr.add(rp * row_step) as *const i16;
        let r_0 = ptr.add(ko * row_step);
        let r_n = ptr.add(rn * row_step) as *const i16;
        let mut c = col_start;
        while c < col_end {
            let pc = c << 1;
            let cur_pair = vld2q_s16(r_0.add(pc));
            let cur = cur_pair.0;
            let p = vld2q_s16(r_p.add(pc)).0;
            let n = vld2q_s16(r_n.add(pc)).0;
            let lo = vaddq_s32(
                vmovl_s16(vget_low_s16(cur)),
                vshrq_n_s32::<1>(vaddq_s32(
                    vaddq_s32(vmovl_s16(vget_low_s16(p)), vmovl_s16(vget_low_s16(n))),
                    c1,
                )),
            );
            let hi = vaddq_s32(
                vmovl_high_s16(cur),
                vshrq_n_s32::<1>(vaddq_s32(
                    vaddq_s32(vmovl_high_s16(p), vmovl_high_s16(n)),
                    c1,
                )),
            );
            let out = vcombine_s16(vmovn_s32(lo), vmovn_s32(hi));
            vst2q_s16(r_0.add(pc), int16x8x2_t(out, cur_pair.1));
            c += 8;
        }
    };

    let predict_copy_row = |col_start: usize, col_end: usize, ko: usize, rp: usize| {
        let r_p = ptr.add(rp * row_step) as *const i16;
        let r_0 = ptr.add(ko * row_step);
        let mut c = col_start;
        while c < col_end {
            let pc = c << 1;
            let cur_pair = vld2q_s16(r_0.add(pc));
            let p = vld2q_s16(r_p.add(pc)).0;
            vst2q_s16(
                r_0.add(pc),
                int16x8x2_t(vaddq_s16(cur_pair.0, p), cur_pair.1),
            );
            c += 8;
        }
    };

    let mut col_start = 0usize;
    while col_start < simd_cols {
        let col_end = (col_start + COL_S2_STRIP).min(simd_cols);
        let mut next_odd = 1usize;

        for k in [0usize, 2, 4] {
            if k > kmax {
                break;
            }
            lift_boundary(col_start, col_end, k);
            if k == 4 {
                predict_avg_row(col_start, col_end, 1, 0, 2);
                next_odd = 3;
            }
        }

        let mut k = 6usize;
        while k + 3 <= kmax {
            let e_m6 = ptr.add((k - 6) * row_step) as *const i16;
            let e_m4 = ptr.add((k - 4) * row_step) as *const i16;
            let o_m3 = ptr.add((k - 3) * row_step);
            let e_m2 = ptr.add((k - 2) * row_step) as *const i16;
            let o_m1 = ptr.add((k - 1) * row_step) as *const i16;
            let e_0 = ptr.add(k * row_step);
            let o_p1 = ptr.add((k + 1) * row_step) as *const i16;
            let o_p3 = ptr.add((k + 3) * row_step) as *const i16;

            let mut c = col_start;
            while c < col_end {
                let pc = c << 1;
                let cur_e_pair = vld2q_s16(e_0.add(pc));
                let vp3_pair = vld2q_s16(o_m3.add(pc));
                let cur_e = cur_e_pair.0;
                let vp3 = vp3_pair.0;
                let vp1 = vld2q_s16(o_m1.add(pc)).0;
                let vn1 = vld2q_s16(o_p1.add(pc)).0;
                let vn3 = vld2q_s16(o_p3.add(pc)).0;

                let vp3_lo = vmovl_s16(vget_low_s16(vp3));
                let vp3_hi = vmovl_high_s16(vp3);

                let new_e_lo = lift4!(
                    vmovl_s16(vget_low_s16(cur_e)),
                    vmovl_s16(vget_low_s16(vp1)),
                    vmovl_s16(vget_low_s16(vn1)),
                    vp3_lo,
                    vmovl_s16(vget_low_s16(vn3))
                );
                let new_e_hi = lift4!(
                    vmovl_high_s16(cur_e),
                    vmovl_high_s16(vp1),
                    vmovl_high_s16(vn1),
                    vp3_hi,
                    vmovl_high_s16(vn3)
                );
                let new_e_16 = vcombine_s16(vmovn_s32(new_e_lo), vmovn_s32(new_e_hi));
                vst2q_s16(e_0.add(pc), int16x8x2_t(new_e_16, cur_e_pair.1));

                let ep3 = vld2q_s16(e_m6.add(pc)).0;
                let ep1 = vld2q_s16(e_m4.add(pc)).0;
                let en1 = vld2q_s16(e_m2.add(pc)).0;
                let new_o_lo = predict4!(
                    vp3_lo,
                    vmovl_s16(vget_low_s16(ep1)),
                    vmovl_s16(vget_low_s16(en1)),
                    vmovl_s16(vget_low_s16(ep3)),
                    vmovl_s16(vget_low_s16(new_e_16))
                );
                let new_o_hi = predict4!(
                    vp3_hi,
                    vmovl_high_s16(ep1),
                    vmovl_high_s16(en1),
                    vmovl_high_s16(ep3),
                    vmovl_high_s16(new_e_16)
                );
                let new_o_16 = vcombine_s16(vmovn_s32(new_o_lo), vmovn_s32(new_o_hi));
                vst2q_s16(o_m3.add(pc), int16x8x2_t(new_o_16, vp3_pair.1));
                c += 8;
            }
            next_odd = k - 1;
            k += 2;
        }

        while k <= kmax {
            lift_boundary(col_start, col_end, k);
            k += 2;
        }

        while next_odd <= kmax {
            let ko = next_odd;
            if ko == 1 {
                if 2 <= kmax {
                    predict_avg_row(col_start, col_end, 1, 0, 2);
                } else {
                    predict_copy_row(col_start, col_end, 1, 0);
                }
            } else if ko <= border {
                predict_inner_row(col_start, col_end, ko);
            } else if ko < kmax {
                predict_avg_row(col_start, col_end, ko, ko - 1, ko + 1);
            } else {
                predict_copy_row(col_start, col_end, ko, ko - 1);
            }
            next_odd += 2;
        }

        col_start = col_end;
    }

    if simd_cols < num_cols {
        col_pass_s_scalar_cols(data, simd_cols, num_cols, kmax, row_step, 2);
    }
}

/// x86_64 AVX2 fused wavefront column pass for `s == 1`.
///
/// Structural mirror of [`col_pass_s1_neon`], using 256-bit AVX2 lanes and
/// `COL_S1_STRIP`-wide horizontal strips to keep both lifting and prediction
/// hot in L1d.
#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn col_pass_s1_avx2(
    data: &mut [i16],
    width: usize,
    height: usize,
    stride: usize,
) {
    use core::arch::x86_64::*;

    if width == 0 || height == 0 {
        return;
    }
    assert!(stride >= width);
    assert!(data.len() >= (height - 1) * stride + width);

    let kmax = height - 1;
    let border = kmax.saturating_sub(3);
    let simd_cols = width & !7;
    let ptr = data.as_mut_ptr();

    let c16 = _mm256_set1_epi32(16);
    let c8 = _mm256_set1_epi32(8);
    let c1 = _mm256_set1_epi32(1);
    let pack_shuf = _mm256_setr_epi8(
        0, 1, 4, 5, 8, 9, 12, 13, -1, -1, -1, -1, -1, -1, -1, -1, 0, 1, 4, 5, 8, 9, 12, 13, -1, -1,
        -1, -1, -1, -1, -1, -1,
    );

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn load_i32x8(p: *const i16) -> __m256i {
        _mm256_cvtepi16_epi32(_mm_loadu_si128(p as *const __m128i))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn load_opt_i32x8(
        ptr: *const i16,
        stride: usize,
        row: Option<usize>,
        c: usize,
    ) -> __m256i {
        match row {
            Some(r) => {
                _mm256_cvtepi16_epi32(_mm_loadu_si128(ptr.add(r * stride + c) as *const __m128i))
            }
            None => _mm256_setzero_si256(),
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn narrow_i16x8(v: __m256i, pack_shuf: __m256i) -> __m128i {
        let shuffled = _mm256_shuffle_epi8(v, pack_shuf);
        let permuted = _mm256_permute4x64_epi64::<0b00_00_10_00>(shuffled);
        _mm256_castsi256_si128(permuted)
    }

    macro_rules! lift8 {
        ($cur:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
            let a = _mm256_add_epi32($p1, $n1);
            let c = _mm256_add_epi32($p3, $n3);
            let nine_a = _mm256_add_epi32(_mm256_slli_epi32::<3>(a), a);
            let delta = _mm256_srai_epi32::<5>(_mm256_sub_epi32(_mm256_add_epi32(nine_a, c16), c));
            _mm256_sub_epi32($cur, delta)
        }};
    }

    macro_rules! predict8 {
        ($cur:expr, $p1:expr, $n1:expr, $p3:expr, $n3:expr) => {{
            let a = _mm256_add_epi32($p1, $n1);
            let c = _mm256_add_epi32($p3, $n3);
            let nine_a = _mm256_add_epi32(_mm256_slli_epi32::<3>(a), a);
            let delta = _mm256_srai_epi32::<4>(_mm256_sub_epi32(_mm256_add_epi32(nine_a, c8), c));
            _mm256_add_epi32($cur, delta)
        }};
    }

    let lift_boundary = |col_start: usize, col_end: usize, k: usize| {
        let r_p3 = (k >= 3).then(|| k - 3);
        let r_p1 = (k >= 1).then(|| k - 1);
        let r_n1 = (k + 1 <= kmax).then_some(k + 1);
        let r_n3 = (k + 3 <= kmax).then_some(k + 3);
        let row_k = ptr.add(k * stride);
        let mut c = col_start;
        while c < col_end {
            let cur = load_i32x8(row_k.add(c));
            let p3 = load_opt_i32x8(ptr, stride, r_p3, c);
            let p1 = load_opt_i32x8(ptr, stride, r_p1, c);
            let n1 = load_opt_i32x8(ptr, stride, r_n1, c);
            let n3 = load_opt_i32x8(ptr, stride, r_n3, c);
            let res = lift8!(cur, p1, n1, p3, n3);
            _mm_storeu_si128(row_k.add(c) as *mut __m128i, narrow_i16x8(res, pack_shuf));
            c += 8;
        }
    };

    let predict_inner_row = |col_start: usize, col_end: usize, ko: usize| {
        let r_m3 = ptr.add((ko - 3) * stride) as *const i16;
        let r_m1 = ptr.add((ko - 1) * stride) as *const i16;
        let r_0 = ptr.add(ko * stride);
        let r_p1 = ptr.add((ko + 1) * stride) as *const i16;
        let r_p3 = ptr.add((ko + 3) * stride) as *const i16;
        let mut c = col_start;
        while c < col_end {
            let cur = load_i32x8(r_0.add(c));
            let p3 = load_i32x8(r_m3.add(c));
            let p1 = load_i32x8(r_m1.add(c));
            let n1 = load_i32x8(r_p1.add(c));
            let n3 = load_i32x8(r_p3.add(c));
            let res = predict8!(cur, p1, n1, p3, n3);
            _mm_storeu_si128(r_0.add(c) as *mut __m128i, narrow_i16x8(res, pack_shuf));
            c += 8;
        }
    };

    let predict_avg_row = |col_start: usize, col_end: usize, ko: usize, rp: usize, rn: usize| {
        let r_p = ptr.add(rp * stride) as *const i16;
        let r_0 = ptr.add(ko * stride);
        let r_n = ptr.add(rn * stride) as *const i16;
        let mut c = col_start;
        while c < col_end {
            let cur = load_i32x8(r_0.add(c));
            let p = load_i32x8(r_p.add(c));
            let n = load_i32x8(r_n.add(c));
            let sum = _mm256_add_epi32(_mm256_add_epi32(p, n), c1);
            let res = _mm256_add_epi32(cur, _mm256_srai_epi32::<1>(sum));
            _mm_storeu_si128(r_0.add(c) as *mut __m128i, narrow_i16x8(res, pack_shuf));
            c += 8;
        }
    };

    let predict_copy_row = |col_start: usize, col_end: usize, ko: usize, rp: usize| {
        let r_p = ptr.add(rp * stride) as *const i16;
        let r_0 = ptr.add(ko * stride);
        let mut c = col_start;
        while c < col_end {
            let cur = _mm_loadu_si128(r_0.add(c) as *const __m128i);
            let p = _mm_loadu_si128(r_p.add(c) as *const __m128i);
            _mm_storeu_si128(r_0.add(c) as *mut __m128i, _mm_add_epi16(cur, p));
            c += 8;
        }
    };

    let mut col_start = 0usize;
    while col_start < simd_cols {
        let col_end = (col_start + COL_S1_STRIP).min(simd_cols);
        let mut next_odd = 1usize;

        for k in [0usize, 2, 4] {
            if k > kmax {
                break;
            }
            lift_boundary(col_start, col_end, k);
            if k == 4 {
                predict_avg_row(col_start, col_end, 1, 0, 2);
                next_odd = 3;
            }
        }

        let mut k = 6usize;
        while k + 3 <= kmax {
            let e_m6 = ptr.add((k - 6) * stride) as *const i16;
            let e_m4 = ptr.add((k - 4) * stride) as *const i16;
            let o_m3 = ptr.add((k - 3) * stride);
            let e_m2 = ptr.add((k - 2) * stride) as *const i16;
            let o_m1 = ptr.add((k - 1) * stride) as *const i16;
            let e_0 = ptr.add(k * stride);
            let o_p1 = ptr.add((k + 1) * stride) as *const i16;
            let o_p3 = ptr.add((k + 3) * stride) as *const i16;

            let mut c = col_start;
            while c < col_end {
                let cur_e = load_i32x8(e_0.add(c));
                let vp3 = load_i32x8(o_m3.add(c));
                let vp1 = load_i32x8(o_m1.add(c));
                let vn1 = load_i32x8(o_p1.add(c));
                let vn3 = load_i32x8(o_p3.add(c));

                let new_e = lift8!(cur_e, vp1, vn1, vp3, vn3);
                let new_e_16 = narrow_i16x8(new_e, pack_shuf);
                _mm_storeu_si128(e_0.add(c) as *mut __m128i, new_e_16);

                let ep3 = load_i32x8(e_m6.add(c));
                let ep1 = load_i32x8(e_m4.add(c));
                let en1 = load_i32x8(e_m2.add(c));
                let en3 = _mm256_cvtepi16_epi32(new_e_16);
                let new_o = predict8!(vp3, ep1, en1, ep3, en3);
                _mm_storeu_si128(o_m3.add(c) as *mut __m128i, narrow_i16x8(new_o, pack_shuf));
                c += 8;
            }
            next_odd = k - 1;
            k += 2;
        }

        while k <= kmax {
            lift_boundary(col_start, col_end, k);
            k += 2;
        }

        while next_odd <= kmax {
            let ko = next_odd;
            if ko == 1 {
                if 2 <= kmax {
                    predict_avg_row(col_start, col_end, 1, 0, 2);
                } else {
                    predict_copy_row(col_start, col_end, 1, 0);
                }
            } else if ko <= border {
                predict_inner_row(col_start, col_end, ko);
            } else if ko < kmax {
                predict_avg_row(col_start, col_end, ko, ko - 1, ko + 1);
            } else {
                predict_copy_row(col_start, col_end, ko, ko - 1);
            }
            next_odd += 2;
        }

        col_start = col_end;
    }

    if simd_cols < width {
        col_pass_s_scalar_cols(data, simd_cols, width, kmax, stride, 1);
    }
}

pub(super) fn col_pass_wide(
    data: &mut [i16],
    width: usize,
    height: usize,
    stride: usize,
    s: usize,
    sd: usize,
    use_simd: bool,
) {
    #[cfg(target_arch = "aarch64")]
    if use_simd && s == 1 {
        #[allow(unsafe_code)]
        unsafe {
            col_pass_s1_neon(data, width, height, stride);
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if use_simd && s == 2 {
        #[allow(unsafe_code)]
        unsafe {
            col_pass_s2_neon(data, width, height, stride);
        }
        return;
    }

    col_pass_body!(
        data = data,
        width = width,
        height = height,
        stride = stride,
        s = s,
        sd = sd,
        use_simd = use_simd,
        zero = i32x8::splat(0),
        load = load8s,
        store = store8s,
        lift = lifting_even,
        predict_inner = predict_inner,
        predict_avg = predict_avg,
        add = add_wide
    );
}

/// Runtime-dispatched x86_64 AVX2 inverse wavelet transform.
///
/// Uses genuine 256-bit `__m256i` AVX2 intrinsics for the column pass (even on
/// portable x86_64 builds without `-C target-feature=+avx2`) and invokes
/// `row_pass_avx2_s1_row` directly at `s == 1`.
#[cfg(all(target_arch = "x86_64", feature = "std"))]
#[allow(unsafe_code, unsafe_op_in_unsafe_fn)]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn inverse_wavelet_transform_from_avx2(
    plane: &mut FlatPlane,
    width: usize,
    height: usize,
    subsample: usize,
    start_scale: usize,
) {
    use core::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn load8s_avx2(slice: &[i16], phys_off: usize, s: usize) -> __m256i {
        if s == 1 {
            let v16 = _mm_loadu_si128(slice.as_ptr().add(phys_off) as *const __m128i);
            return _mm256_cvtepi16_epi32(v16);
        }
        if s == 2 && phys_off + 16 <= slice.len() {
            let raw = _mm256_loadu_si256(slice.as_ptr().add(phys_off) as *const __m256i);
            return _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(raw));
        }
        let ptr = slice.as_ptr().add(phys_off);
        _mm256_setr_epi32(
            *ptr as i32,
            *ptr.add(s) as i32,
            *ptr.add(2 * s) as i32,
            *ptr.add(3 * s) as i32,
            *ptr.add(4 * s) as i32,
            *ptr.add(5 * s) as i32,
            *ptr.add(6 * s) as i32,
            *ptr.add(7 * s) as i32,
        )
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn store8s_avx2(slice: &mut [i16], phys_off: usize, s: usize, v: __m256i) {
        if s == 1 {
            let shuf = _mm256_setr_epi8(
                0, 1, 4, 5, 8, 9, 12, 13, -1, -1, -1, -1, -1, -1, -1, -1, 0, 1, 4, 5, 8, 9, 12, 13,
                -1, -1, -1, -1, -1, -1, -1, -1,
            );
            let shuffled = _mm256_shuffle_epi8(v, shuf);
            let permuted = _mm256_permute4x64_epi64::<0b00_00_10_00>(shuffled);
            let result = _mm256_castsi256_si128(permuted);
            _mm_storeu_si128(slice.as_mut_ptr().add(phys_off) as *mut __m128i, result);
            return;
        }
        let a: [i32; 8] = core::mem::transmute(v);
        let ptr = slice.as_mut_ptr().add(phys_off);
        for (j, &val) in a.iter().enumerate() {
            *ptr.add(j * s) = val as i16;
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn lifting_even_avx2(
        cur: __m256i,
        p1: __m256i,
        n1: __m256i,
        p3: __m256i,
        n3: __m256i,
    ) -> __m256i {
        let a = _mm256_add_epi32(p1, n1);
        let c = _mm256_add_epi32(p3, n3);
        let nine_a = _mm256_add_epi32(_mm256_slli_epi32::<3>(a), a);
        let delta = _mm256_srai_epi32::<5>(_mm256_sub_epi32(
            _mm256_add_epi32(nine_a, _mm256_set1_epi32(16)),
            c,
        ));
        _mm256_sub_epi32(cur, delta)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn predict_inner_avx2(
        cur: __m256i,
        p1: __m256i,
        n1: __m256i,
        p3: __m256i,
        n3: __m256i,
    ) -> __m256i {
        let a = _mm256_add_epi32(p1, n1);
        let c = _mm256_add_epi32(p3, n3);
        let nine_a = _mm256_add_epi32(_mm256_slli_epi32::<3>(a), a);
        let delta = _mm256_srai_epi32::<4>(_mm256_sub_epi32(
            _mm256_add_epi32(nine_a, _mm256_set1_epi32(8)),
            c,
        ));
        _mm256_add_epi32(cur, delta)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn predict_avg_avx2(cur: __m256i, p: __m256i, n: __m256i) -> __m256i {
        let sum = _mm256_add_epi32(_mm256_add_epi32(p, n), _mm256_set1_epi32(1));
        _mm256_add_epi32(cur, _mm256_srai_epi32::<1>(sum))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn add_avx2(a: __m256i, b: __m256i) -> __m256i {
        _mm256_add_epi32(a, b)
    }

    let stride = plane.stride;
    let data = plane.data.as_mut_slice();
    let mut s = start_scale;
    let mut s_degree: u32 = start_scale.trailing_zeros();

    while s >= subsample {
        let sd = s_degree as usize;
        let use_simd = s <= 4;

        if s == 1 {
            col_pass_s1_avx2(data, width, height, stride);
            for row in 0..height {
                row_pass_avx2_s1_row(data, row * stride, width);
            }
        } else {
            col_pass_body!(
                data = data,
                width = width,
                height = height,
                stride = stride,
                s = s,
                sd = sd,
                use_simd = use_simd,
                zero = _mm256_setzero_si256(),
                load = load8s_avx2,
                store = store8s_avx2,
                lift = lifting_even_avx2,
                predict_inner = predict_inner_avx2,
                predict_avg = predict_avg_avx2,
                add = add_avx2
            );
            row_pass_inner(data, width, height, stride, s, sd, true);
        }

        s >>= 1;
        s_degree = s_degree.saturating_sub(1);
    }
}

pub(super) fn inverse_wavelet_transform(
    plane: &mut FlatPlane,
    width: usize,
    height: usize,
    subsample: usize,
) {
    inverse_wavelet_transform_from(plane, width, height, subsample, 16);
}

/// Like `inverse_wavelet_transform` but begins at `start_scale` instead of 16.
///
/// Use `start_scale = 16 / sub` when operating on a compact plane produced by
/// subsampling the coefficient scatter by factor `sub`.  For example, the sub=2
/// compact plane only contains coefficients up to scale 8, so the s=16 pass
/// would be purely spurious.
pub(super) fn inverse_wavelet_transform_from(
    plane: &mut FlatPlane,
    width: usize,
    height: usize,
    subsample: usize,
    start_scale: usize,
) {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    if std::is_x86_feature_detected!("avx2") {
        #[allow(unsafe_code)]
        unsafe {
            inverse_wavelet_transform_from_avx2(plane, width, height, subsample, start_scale);
        }
        return;
    }

    let stride = plane.stride;
    let data = plane.data.as_mut_slice();
    let mut s = start_scale;
    let mut s_degree: u32 = start_scale.trailing_zeros();

    while s >= subsample {
        let sd = s_degree as usize;
        let use_simd = s <= 4;

        col_pass_wide(data, width, height, stride, s, sd, use_simd);
        row_pass_inner(data, width, height, stride, s, sd, true);

        s >>= 1;
        s_degree = s_degree.saturating_sub(1);
    }
}
