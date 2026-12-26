// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/arch/dotproductneon.cpp
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! aarch64 int8 GEMM kernels (called by gemm.rs). Since integer sums are exact the
//! accumulation order is free -> all kernels are bit-exact with the scalar reference.
//!
//! Packing layouts (in both, rows are padded to 16-wide panels and k is zero-padded to a multiple of 16):
//!  * "panel" (sdot / plain NEON): wp[(pnl*ng + g)*64 + rr*4 + e] = W[pnl*16 + rr][4g + e]
//!    One 16-byte vector = 4 rows x 4 k; `sdot v.4s, w.16b, x.4b[lane]` gives 4 MACs each to 4 rows.
//!  * "mmla" (i8mm): wm[((pnl*kb + b)*8 + rp)*16 + rr*8 + e] = W[pnl*16 + 2rp + rr][8b + e]
//!    One vector = 2 rows x 8 k; `smmla` computes (2 rows x 8 k)·(2 columns x 8 k)^T -> 2x2 i32 (32 MAC).
//!
//! The dotprod / i8mm intrinsics are still unstable in Rust (stdarch_neon_dotprod/i8mm), so single-
//! instruction inline asm is used; feature availability is checked at run time by gemm::isa().
#![cfg(target_arch = "aarch64")]
// Explicitly indexed loops (accumulator grid) in the kernels are deliberate: constant bounds fully unroll.
#![allow(clippy::needless_range_loop)]

use std::arch::aarch64::*;
use std::arch::asm;

/// acc += W(4 rows x 4 k, 16 bytes) · x[4*L .. 4*L+4]   (4-element dot product per row)
#[inline(always)]
unsafe fn sdot<const L: i32>(mut acc: int32x4_t, w: int8x16_t, x: int8x16_t) -> int32x4_t {
    unsafe {
        asm!(".arch_extension dotprod", "sdot {a:v}.4s, {w:v}.16b, {x:v}.4b[{l}]",
             a = inout(vreg) acc, w = in(vreg) w, x = in(vreg) x, l = const L,
             options(pure, nomem, nostack, preserves_flags));
    }
    acc
}

/// acc(2x2) += A(2 rows x 8) · B(2 columns x 8)^T ; acc = [a0b0, a0b1, a1b0, a1b1]
#[inline(always)]
unsafe fn smmla(mut acc: int32x4_t, a: int8x16_t, b: int8x16_t) -> int32x4_t {
    unsafe {
        asm!(".arch_extension i8mm", "smmla {a:v}.4s, {w:v}.16b, {x:v}.16b",
             a = inout(vreg) acc, w = in(vreg) a, x = in(vreg) b,
             options(pure, nomem, nostack, preserves_flags));
    }
    acc
}

/// Packs contiguous row blocks directly into a zero-initialized `mp * kq` "panel" buffer.
pub fn pack_panel_blocks_into(
    w: &mut [i8],
    blocks: &[(&[i8], usize)],
    stride: usize,
    c0: usize,
    k: usize,
    kq: usize,
) {
    let ng = kq / 4;
    let mut r = 0;
    for &(src, rows) in blocks {
        for lr in 0..rows {
            let (pnl, rr) = (r / 16, r % 16);
            let row = &src[lr * stride + c0..lr * stride + c0 + k];
            for (c, &v) in row.iter().enumerate() {
                w[(pnl * ng + c / 4) * 64 + rr * 4 + c % 4] = v;
            }
            r += 1;
        }
    }
}

/// Packs contiguous row blocks directly into a zero-initialized `mp * kq` "mmla" buffer.
pub fn pack_mmla_blocks_into(
    w: &mut [i8],
    blocks: &[(&[i8], usize)],
    stride: usize,
    c0: usize,
    k: usize,
    kq: usize,
) {
    let kb = kq / 8;
    let mut r = 0;
    for &(src, rows) in blocks {
        for lr in 0..rows {
            let (pnl, rr) = (r / 16, r % 16);
            let row = &src[lr * stride + c0..lr * stride + c0 + k];
            for (c, &v) in row.iter().enumerate() {
                w[((pnl * kb + c / 8) * 8 + rr / 2) * 16 + (rr % 2) * 8 + c % 8] = v;
            }
            r += 1;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// sdot kernel: P panels (16P rows) x N columns, 4PN accumulators.

#[inline(always)]
unsafe fn tile_dot<const P: usize, const N: usize>(
    w: *const i8,
    pstride: usize,
    x: &[*const i8; N],
    ng: usize,
    out: &[*mut i32; N],
) {
    unsafe {
        let mut acc = [[[vdupq_n_s32(0); 4]; P]; N];
        let mut g = 0;
        while g < ng {
            let xv: [int8x16_t; N] = std::array::from_fn(|j| vld1q_s8(x[j].add(g * 4)));
            macro_rules! step {
                ($s:literal) => {
                    for p in 0..P {
                        let wb = w.add(p * pstride + (g + $s) * 64);
                        for q in 0..4 {
                            let wv = vld1q_s8(wb.add(q * 16));
                            for j in 0..N {
                                acc[j][p][q] = sdot::<$s>(acc[j][p][q], wv, xv[j]);
                            }
                        }
                    }
                };
            }
            step!(0);
            step!(1);
            step!(2);
            step!(3);
            g += 4;
        }
        for j in 0..N {
            for p in 0..P {
                for q in 0..4 {
                    vst1q_s32(out[j].add(p * 16 + q * 4), acc[j][p][q]);
                }
            }
        }
    }
}

/// out[j*mp + r] = sum_c W[r][c] x_j[c]. `xcol(j)` is the start of column j (kq readable bytes, pads are 0).
#[target_feature(enable = "neon,dotprod")]
pub unsafe fn gemm_dot(
    w: &[i8],
    mp: usize,
    kq: usize,
    xcol: impl Fn(usize) -> *const i8,
    n: usize,
    out: &mut [i32],
) {
    unsafe {
        let ng = kq / 4;
        let pstride = ng * 64;
        let np = mp / 16;
        let wp = w.as_ptr();
        let op = out.as_mut_ptr();
        if n == 1 {
            // GEMV: single column, large row block (4 panels = 16 independent accumulators).
            let x = [xcol(0)];
            let mut p = 0;
            while p + 4 <= np {
                tile_dot::<4, 1>(wp.add(p * pstride), pstride, &x, ng, &[op.add(p * 16)]);
                p += 4;
            }
            match np - p {
                3 => tile_dot::<3, 1>(wp.add(p * pstride), pstride, &x, ng, &[op.add(p * 16)]),
                2 => tile_dot::<2, 1>(wp.add(p * pstride), pstride, &x, ng, &[op.add(p * 16)]),
                1 => tile_dot::<1, 1>(wp.add(p * pstride), pstride, &x, ng, &[op.add(p * 16)]),
                _ => {}
            }
            return;
        }
        // GEMM: panel pair on the outside (weights stay in L1), columns inside in pairs of 2.
        let mut p = 0;
        while p < np {
            let pw = wp.add(p * pstride);
            let o = op.add(p * 16);
            if p + 2 <= np {
                let mut j = 0;
                while j + 3 <= n {
                    tile_dot::<2, 3>(
                        pw,
                        pstride,
                        &[xcol(j), xcol(j + 1), xcol(j + 2)],
                        ng,
                        &[o.add(j * mp), o.add((j + 1) * mp), o.add((j + 2) * mp)],
                    );
                    j += 3;
                }
                match n - j {
                    2 => tile_dot::<2, 2>(
                        pw,
                        pstride,
                        &[xcol(j), xcol(j + 1)],
                        ng,
                        &[o.add(j * mp), o.add((j + 1) * mp)],
                    ),
                    1 => tile_dot::<2, 1>(pw, pstride, &[xcol(j)], ng, &[o.add(j * mp)]),
                    _ => {}
                }
                p += 2;
            } else {
                let mut j = 0;
                while j + 4 <= n {
                    tile_dot::<1, 4>(
                        pw,
                        pstride,
                        &[xcol(j), xcol(j + 1), xcol(j + 2), xcol(j + 3)],
                        ng,
                        &[
                            o.add(j * mp),
                            o.add((j + 1) * mp),
                            o.add((j + 2) * mp),
                            o.add((j + 3) * mp),
                        ],
                    );
                    j += 4;
                }
                while j < n {
                    tile_dot::<1, 1>(pw, pstride, &[xcol(j)], ng, &[o.add(j * mp)]);
                    j += 1;
                }
                p += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Plain NEON (ARMv8.0 without dotprod): same "panel" layout; smull + sadalp. The i8*i8 product
// fits in i16 (at most 16384) and sadalp adds i16 pairs directly into i32 -> no overflow.

#[inline(always)]
unsafe fn tile_neon<const P: usize, const N: usize>(
    w: *const i8,
    pstride: usize,
    x: &[*const i8; N],
    ng: usize,
    out: &[*mut i32; N],
) {
    unsafe {
        // [j][p][q][0: rows 0-1, 1: rows 2-3]
        let mut acc = [[[[vdupq_n_s32(0); 2]; 4]; P]; N];
        for g in 0..ng {
            let xb: [int8x16_t; N] = std::array::from_fn(|j| {
                vreinterpretq_s8_s32(vdupq_n_s32(
                    (x[j].add(g * 4) as *const i32).read_unaligned(),
                ))
            });
            for p in 0..P {
                let wb = w.add(p * pstride + g * 64);
                for q in 0..4 {
                    let wv = vld1q_s8(wb.add(q * 16));
                    for j in 0..N {
                        let lo = vmull_s8(vget_low_s8(wv), vget_low_s8(xb[j]));
                        let hi = vmull_high_s8(wv, xb[j]);
                        acc[j][p][q][0] = vpadalq_s16(acc[j][p][q][0], lo);
                        acc[j][p][q][1] = vpadalq_s16(acc[j][p][q][1], hi);
                    }
                }
            }
        }
        for j in 0..N {
            for p in 0..P {
                for q in 0..4 {
                    vst1q_s32(
                        out[j].add(p * 16 + q * 4),
                        vpaddq_s32(acc[j][p][q][0], acc[j][p][q][1]),
                    );
                }
            }
        }
    }
}

#[target_feature(enable = "neon")]
pub unsafe fn gemm_neon(
    w: &[i8],
    mp: usize,
    kq: usize,
    xcol: impl Fn(usize) -> *const i8,
    n: usize,
    out: &mut [i32],
) {
    unsafe {
        let ng = kq / 4;
        let pstride = ng * 64;
        let np = mp / 16;
        let wp = w.as_ptr();
        let op = out.as_mut_ptr();
        let mut p = 0;
        while p < np {
            let pw = wp.add(p * pstride);
            let o = op.add(p * 16);
            if p + 2 <= np {
                for j in 0..n {
                    tile_neon::<2, 1>(pw, pstride, &[xcol(j)], ng, &[o.add(j * mp)]);
                }
                p += 2;
            } else {
                let mut j = 0;
                while j + 2 <= n {
                    tile_neon::<1, 2>(
                        pw,
                        pstride,
                        &[xcol(j), xcol(j + 1)],
                        ng,
                        &[o.add(j * mp), o.add((j + 1) * mp)],
                    );
                    j += 2;
                }
                if j < n {
                    tile_neon::<1, 1>(pw, pstride, &[xcol(j)], ng, &[o.add(j * mp)]);
                }
                p += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// i8mm kernel. x is packed in column pairs: xm[(cp*kb + b)*16 + cc*8 + e] = x[2cp+cc][8b+e]
// (for odd n the last column is zero). P panels x C column pairs, 8PC accumulators.

/// Packs x into the mmla layout; `xcol(j)` is the start of column j (k bytes).
pub fn pack_x_mmla(
    buf: &mut Vec<u8>,
    k: usize,
    kq: usize,
    n: usize,
    xcol: impl Fn(usize) -> *const i8,
) {
    let kb = kq / 8;
    let ncp = n.div_ceil(2);
    buf.clear();
    buf.resize(ncp * kq * 2, 0);
    let bp = buf.as_mut_ptr();
    let (full, rem) = (k / 8, k % 8);
    for j in 0..n {
        let d0 = (j / 2) * kb * 16 + (j % 2) * 8;
        // SAFETY: the caller guarantees k valid bytes starting at xcol(j); the destination
        // indices stay inside d0 + b*16 + 8 <= ncp*kb*16 (b < kb).
        unsafe {
            let src = xcol(j) as *const u8;
            for b in 0..full {
                (bp.add(d0 + b * 16) as *mut u64)
                    .write_unaligned((src.add(b * 8) as *const u64).read_unaligned());
            }
            if rem > 0 {
                std::ptr::copy_nonoverlapping(src.add(full * 8), bp.add(d0 + full * 16), rem);
            }
        }
    }
}

#[inline(always)]
unsafe fn tile_mmla<const P: usize, const C: usize>(
    w: *const i8,
    pstride: usize,
    x: &[*const i8; C],
    kb: usize,
    out: &[*mut i32; C],
    two: &[bool; C],
    mp: usize,
) {
    unsafe {
        let mut acc = [[[vdupq_n_s32(0); 8]; P]; C];
        for b in 0..kb {
            let xv: [int8x16_t; C] = std::array::from_fn(|c| vld1q_s8(x[c].add(b * 16)));
            for p in 0..P {
                let wb = w.add(p * pstride + b * 128);
                for q in 0..8 {
                    let wv = vld1q_s8(wb.add(q * 16));
                    for c in 0..C {
                        acc[c][p][q] = smmla(acc[c][p][q], wv, xv[c]);
                    }
                }
            }
        }
        for c in 0..C {
            for p in 0..P {
                for q in 0..4 {
                    let (a, b) = (acc[c][p][2 * q], acc[c][p][2 * q + 1]);
                    vst1q_s32(out[c].add(p * 16 + q * 4), vuzp1q_s32(a, b));
                    if two[c] {
                        vst1q_s32(out[c].add(mp + p * 16 + q * 4), vuzp2q_s32(a, b));
                    }
                }
            }
        }
    }
}

/// `xm`: output of pack_x_mmla.
#[target_feature(enable = "neon,i8mm")]
pub unsafe fn gemm_mmla(w: &[i8], mp: usize, kq: usize, xm: &[u8], n: usize, out: &mut [i32]) {
    unsafe {
        let kb = kq / 8;
        let pstride = kb * 128;
        let np = mp / 16;
        let ncp = n.div_ceil(2);
        let wp = w.as_ptr();
        let op = out.as_mut_ptr();
        let xp = xm.as_ptr() as *const i8;
        let xc = |cp: usize| xp.add(cp * kb * 16);
        let two = |cp: usize| 2 * cp + 1 < n;
        let oc = |o: *mut i32, cp: usize| o.add(2 * cp * mp);
        if ncp == 1 {
            let mut p = 0;
            while p + 2 <= np {
                tile_mmla::<2, 1>(
                    wp.add(p * pstride),
                    pstride,
                    &[xc(0)],
                    kb,
                    &[op.add(p * 16)],
                    &[two(0)],
                    mp,
                );
                p += 2;
            }
            if p < np {
                tile_mmla::<1, 1>(
                    wp.add(p * pstride),
                    pstride,
                    &[xc(0)],
                    kb,
                    &[op.add(p * 16)],
                    &[two(0)],
                    mp,
                );
            }
            return;
        }
        let mut p = 0;
        while p < np {
            let pw = wp.add(p * pstride);
            let o = op.add(p * 16);
            let mut c = 0;
            while c + 2 <= ncp {
                tile_mmla::<1, 2>(
                    pw,
                    pstride,
                    &[xc(c), xc(c + 1)],
                    kb,
                    &[oc(o, c), oc(o, c + 1)],
                    &[two(c), two(c + 1)],
                    mp,
                );
                c += 2;
            }
            if c < ncp {
                tile_mmla::<1, 1>(pw, pstride, &[xc(c)], kb, &[oc(o, c)], &[two(c)], mp);
            }
            p += 1;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// f32 packed 8-row panel SGEMM (NEON FMA).
// Wp8 is packed as [mp/8][k][8]. B-panel Xp is packed as [ceil(n/4)][k][4] for n >= 2.
// Post-dot bias (`bias_after`) is added after the k-loop so `(sum_k w*x) + bias` matches
// sequential accumulation.

#[inline(always)]
unsafe fn gemv_f32_neon_strip16<const ACC: bool>(
    wp0: *const f32,
    wp1: *const f32,
    k: usize,
    bias_after: *const f32,
    x: *const f32,
    y: *mut f32,
) {
    unsafe {
        let (mut a0, mut a1, mut a2, mut a3) = if ACC {
            (
                vld1q_f32(y),
                vld1q_f32(y.add(4)),
                vld1q_f32(y.add(8)),
                vld1q_f32(y.add(12)),
            )
        } else {
            let z = vdupq_n_f32(0.0);
            (z, z, z, z)
        };
        let mut p0 = wp0;
        let mut p1 = wp1;
        let mut c = 0;
        while c + 4 <= k {
            let xv = vld1q_f32(x.add(c));
            a0 = vfmaq_laneq_f32::<0>(a0, vld1q_f32(p0), xv);
            a1 = vfmaq_laneq_f32::<0>(a1, vld1q_f32(p0.add(4)), xv);
            a2 = vfmaq_laneq_f32::<0>(a2, vld1q_f32(p1), xv);
            a3 = vfmaq_laneq_f32::<0>(a3, vld1q_f32(p1.add(4)), xv);

            a0 = vfmaq_laneq_f32::<1>(a0, vld1q_f32(p0.add(8)), xv);
            a1 = vfmaq_laneq_f32::<1>(a1, vld1q_f32(p0.add(12)), xv);
            a2 = vfmaq_laneq_f32::<1>(a2, vld1q_f32(p1.add(8)), xv);
            a3 = vfmaq_laneq_f32::<1>(a3, vld1q_f32(p1.add(12)), xv);

            a0 = vfmaq_laneq_f32::<2>(a0, vld1q_f32(p0.add(16)), xv);
            a1 = vfmaq_laneq_f32::<2>(a1, vld1q_f32(p0.add(20)), xv);
            a2 = vfmaq_laneq_f32::<2>(a2, vld1q_f32(p1.add(16)), xv);
            a3 = vfmaq_laneq_f32::<2>(a3, vld1q_f32(p1.add(20)), xv);

            a0 = vfmaq_laneq_f32::<3>(a0, vld1q_f32(p0.add(24)), xv);
            a1 = vfmaq_laneq_f32::<3>(a1, vld1q_f32(p0.add(28)), xv);
            a2 = vfmaq_laneq_f32::<3>(a2, vld1q_f32(p1.add(24)), xv);
            a3 = vfmaq_laneq_f32::<3>(a3, vld1q_f32(p1.add(28)), xv);

            p0 = p0.add(32);
            p1 = p1.add(32);
            c += 4;
        }
        while c < k {
            let xv = *x.add(c);
            a0 = vfmaq_n_f32(a0, vld1q_f32(p0), xv);
            a1 = vfmaq_n_f32(a1, vld1q_f32(p0.add(4)), xv);
            a2 = vfmaq_n_f32(a2, vld1q_f32(p1), xv);
            a3 = vfmaq_n_f32(a3, vld1q_f32(p1.add(4)), xv);
            p0 = p0.add(8);
            p1 = p1.add(8);
            c += 1;
        }
        if !bias_after.is_null() {
            a0 = vaddq_f32(a0, vld1q_f32(bias_after));
            a1 = vaddq_f32(a1, vld1q_f32(bias_after.add(4)));
            a2 = vaddq_f32(a2, vld1q_f32(bias_after.add(8)));
            a3 = vaddq_f32(a3, vld1q_f32(bias_after.add(12)));
        }
        vst1q_f32(y, a0);
        vst1q_f32(y.add(4), a1);
        vst1q_f32(y.add(8), a2);
        vst1q_f32(y.add(12), a3);
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn gemm16x4_neon_strip<const ACC: bool>(
    wp0: *const f32,
    wp1: *const f32,
    k: usize,
    bias_after: *const f32,
    xp_all: *const f32,
    tail1: *const f32,
    n: usize,
    y_col0: *mut f32,
    out_stride: usize,
) {
    unsafe {
        let z = vdupq_n_f32(0.0);
        let has_bias = !bias_after.is_null();
        let (b0, b1, b2, b3) = if has_bias {
            (
                vld1q_f32(bias_after),
                vld1q_f32(bias_after.add(4)),
                vld1q_f32(bias_after.add(8)),
                vld1q_f32(bias_after.add(12)),
            )
        } else {
            (z, z, z, z)
        };
        let mut b = 0;
        while b + 4 <= n {
            let yb = y_col0.add(b * out_stride);
            let y0 = yb;
            let y1 = yb.add(out_stride);
            let y2 = yb.add(2 * out_stride);
            let y3 = yb.add(3 * out_stride);
            let (mut c00, mut c01, mut c02, mut c03) = if ACC {
                (vld1q_f32(y0), vld1q_f32(y1), vld1q_f32(y2), vld1q_f32(y3))
            } else {
                (z, z, z, z)
            };
            let (mut c10, mut c11, mut c12, mut c13) = if ACC {
                (
                    vld1q_f32(y0.add(4)),
                    vld1q_f32(y1.add(4)),
                    vld1q_f32(y2.add(4)),
                    vld1q_f32(y3.add(4)),
                )
            } else {
                (z, z, z, z)
            };
            let (mut c20, mut c21, mut c22, mut c23) = if ACC {
                (
                    vld1q_f32(y0.add(8)),
                    vld1q_f32(y1.add(8)),
                    vld1q_f32(y2.add(8)),
                    vld1q_f32(y3.add(8)),
                )
            } else {
                (z, z, z, z)
            };
            let (mut c30, mut c31, mut c32, mut c33) = if ACC {
                (
                    vld1q_f32(y0.add(12)),
                    vld1q_f32(y1.add(12)),
                    vld1q_f32(y2.add(12)),
                    vld1q_f32(y3.add(12)),
                )
            } else {
                (z, z, z, z)
            };
            let mut p0 = wp0;
            let mut p1 = wp1;
            let mut xp = xp_all.add(b * k);
            let mut kk = 0;
            while kk + 2 <= k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let w2 = vld1q_f32(p1);
                let w3 = vld1q_f32(p1.add(4));
                let xv = vld1q_f32(xp);
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c20 = vfmaq_laneq_f32::<0>(c20, w2, xv);
                c30 = vfmaq_laneq_f32::<0>(c30, w3, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c21 = vfmaq_laneq_f32::<1>(c21, w2, xv);
                c31 = vfmaq_laneq_f32::<1>(c31, w3, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c22 = vfmaq_laneq_f32::<2>(c22, w2, xv);
                c32 = vfmaq_laneq_f32::<2>(c32, w3, xv);
                c03 = vfmaq_laneq_f32::<3>(c03, w0, xv);
                c13 = vfmaq_laneq_f32::<3>(c13, w1, xv);
                c23 = vfmaq_laneq_f32::<3>(c23, w2, xv);
                c33 = vfmaq_laneq_f32::<3>(c33, w3, xv);

                let w0 = vld1q_f32(p0.add(8));
                let w1 = vld1q_f32(p0.add(12));
                let w2 = vld1q_f32(p1.add(8));
                let w3 = vld1q_f32(p1.add(12));
                let xv = vld1q_f32(xp.add(4));
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c20 = vfmaq_laneq_f32::<0>(c20, w2, xv);
                c30 = vfmaq_laneq_f32::<0>(c30, w3, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c21 = vfmaq_laneq_f32::<1>(c21, w2, xv);
                c31 = vfmaq_laneq_f32::<1>(c31, w3, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c22 = vfmaq_laneq_f32::<2>(c22, w2, xv);
                c32 = vfmaq_laneq_f32::<2>(c32, w3, xv);
                c03 = vfmaq_laneq_f32::<3>(c03, w0, xv);
                c13 = vfmaq_laneq_f32::<3>(c13, w1, xv);
                c23 = vfmaq_laneq_f32::<3>(c23, w2, xv);
                c33 = vfmaq_laneq_f32::<3>(c33, w3, xv);

                p0 = p0.add(16);
                p1 = p1.add(16);
                xp = xp.add(8);
                kk += 2;
            }
            if kk < k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let w2 = vld1q_f32(p1);
                let w3 = vld1q_f32(p1.add(4));
                let xv = vld1q_f32(xp);
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c20 = vfmaq_laneq_f32::<0>(c20, w2, xv);
                c30 = vfmaq_laneq_f32::<0>(c30, w3, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c21 = vfmaq_laneq_f32::<1>(c21, w2, xv);
                c31 = vfmaq_laneq_f32::<1>(c31, w3, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c22 = vfmaq_laneq_f32::<2>(c22, w2, xv);
                c32 = vfmaq_laneq_f32::<2>(c32, w3, xv);
                c03 = vfmaq_laneq_f32::<3>(c03, w0, xv);
                c13 = vfmaq_laneq_f32::<3>(c13, w1, xv);
                c23 = vfmaq_laneq_f32::<3>(c23, w2, xv);
                c33 = vfmaq_laneq_f32::<3>(c33, w3, xv);
            }
            if has_bias {
                vst1q_f32(y0, vaddq_f32(c00, b0));
                vst1q_f32(y0.add(4), vaddq_f32(c10, b1));
                vst1q_f32(y0.add(8), vaddq_f32(c20, b2));
                vst1q_f32(y0.add(12), vaddq_f32(c30, b3));
                vst1q_f32(y1, vaddq_f32(c01, b0));
                vst1q_f32(y1.add(4), vaddq_f32(c11, b1));
                vst1q_f32(y1.add(8), vaddq_f32(c21, b2));
                vst1q_f32(y1.add(12), vaddq_f32(c31, b3));
                vst1q_f32(y2, vaddq_f32(c02, b0));
                vst1q_f32(y2.add(4), vaddq_f32(c12, b1));
                vst1q_f32(y2.add(8), vaddq_f32(c22, b2));
                vst1q_f32(y2.add(12), vaddq_f32(c32, b3));
                vst1q_f32(y3, vaddq_f32(c03, b0));
                vst1q_f32(y3.add(4), vaddq_f32(c13, b1));
                vst1q_f32(y3.add(8), vaddq_f32(c23, b2));
                vst1q_f32(y3.add(12), vaddq_f32(c33, b3));
            } else {
                vst1q_f32(y0, c00);
                vst1q_f32(y0.add(4), c10);
                vst1q_f32(y0.add(8), c20);
                vst1q_f32(y0.add(12), c30);
                vst1q_f32(y1, c01);
                vst1q_f32(y1.add(4), c11);
                vst1q_f32(y1.add(8), c21);
                vst1q_f32(y1.add(12), c31);
                vst1q_f32(y2, c02);
                vst1q_f32(y2.add(4), c12);
                vst1q_f32(y2.add(8), c22);
                vst1q_f32(y2.add(12), c32);
                vst1q_f32(y3, c03);
                vst1q_f32(y3.add(4), c13);
                vst1q_f32(y3.add(8), c23);
                vst1q_f32(y3.add(12), c33);
            }
            b += 4;
        }
        let rem = n - b;
        if rem == 3 {
            let yb = y_col0.add(b * out_stride);
            let y0 = yb;
            let y1 = yb.add(out_stride);
            let y2 = yb.add(2 * out_stride);
            let (mut c00, mut c01, mut c02) = if ACC {
                (vld1q_f32(y0), vld1q_f32(y1), vld1q_f32(y2))
            } else {
                (z, z, z)
            };
            let (mut c10, mut c11, mut c12) = if ACC {
                (
                    vld1q_f32(y0.add(4)),
                    vld1q_f32(y1.add(4)),
                    vld1q_f32(y2.add(4)),
                )
            } else {
                (z, z, z)
            };
            let (mut c20, mut c21, mut c22) = if ACC {
                (
                    vld1q_f32(y0.add(8)),
                    vld1q_f32(y1.add(8)),
                    vld1q_f32(y2.add(8)),
                )
            } else {
                (z, z, z)
            };
            let (mut c30, mut c31, mut c32) = if ACC {
                (
                    vld1q_f32(y0.add(12)),
                    vld1q_f32(y1.add(12)),
                    vld1q_f32(y2.add(12)),
                )
            } else {
                (z, z, z)
            };
            let mut p0 = wp0;
            let mut p1 = wp1;
            let mut xp = xp_all.add(b * k);
            let mut kk = 0;
            while kk + 2 <= k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let w2 = vld1q_f32(p1);
                let w3 = vld1q_f32(p1.add(4));
                let xv = vld1q_f32(xp);
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c20 = vfmaq_laneq_f32::<0>(c20, w2, xv);
                c30 = vfmaq_laneq_f32::<0>(c30, w3, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c21 = vfmaq_laneq_f32::<1>(c21, w2, xv);
                c31 = vfmaq_laneq_f32::<1>(c31, w3, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c22 = vfmaq_laneq_f32::<2>(c22, w2, xv);
                c32 = vfmaq_laneq_f32::<2>(c32, w3, xv);

                let w0 = vld1q_f32(p0.add(8));
                let w1 = vld1q_f32(p0.add(12));
                let w2 = vld1q_f32(p1.add(8));
                let w3 = vld1q_f32(p1.add(12));
                let xv = vld1q_f32(xp.add(4));
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c20 = vfmaq_laneq_f32::<0>(c20, w2, xv);
                c30 = vfmaq_laneq_f32::<0>(c30, w3, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c21 = vfmaq_laneq_f32::<1>(c21, w2, xv);
                c31 = vfmaq_laneq_f32::<1>(c31, w3, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c22 = vfmaq_laneq_f32::<2>(c22, w2, xv);
                c32 = vfmaq_laneq_f32::<2>(c32, w3, xv);

                p0 = p0.add(16);
                p1 = p1.add(16);
                xp = xp.add(8);
                kk += 2;
            }
            if kk < k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let w2 = vld1q_f32(p1);
                let w3 = vld1q_f32(p1.add(4));
                let xv = vld1q_f32(xp);
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c20 = vfmaq_laneq_f32::<0>(c20, w2, xv);
                c30 = vfmaq_laneq_f32::<0>(c30, w3, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c21 = vfmaq_laneq_f32::<1>(c21, w2, xv);
                c31 = vfmaq_laneq_f32::<1>(c31, w3, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c22 = vfmaq_laneq_f32::<2>(c22, w2, xv);
                c32 = vfmaq_laneq_f32::<2>(c32, w3, xv);
            }
            if has_bias {
                vst1q_f32(y0, vaddq_f32(c00, b0));
                vst1q_f32(y0.add(4), vaddq_f32(c10, b1));
                vst1q_f32(y0.add(8), vaddq_f32(c20, b2));
                vst1q_f32(y0.add(12), vaddq_f32(c30, b3));
                vst1q_f32(y1, vaddq_f32(c01, b0));
                vst1q_f32(y1.add(4), vaddq_f32(c11, b1));
                vst1q_f32(y1.add(8), vaddq_f32(c21, b2));
                vst1q_f32(y1.add(12), vaddq_f32(c31, b3));
                vst1q_f32(y2, vaddq_f32(c02, b0));
                vst1q_f32(y2.add(4), vaddq_f32(c12, b1));
                vst1q_f32(y2.add(8), vaddq_f32(c22, b2));
                vst1q_f32(y2.add(12), vaddq_f32(c32, b3));
            } else {
                vst1q_f32(y0, c00);
                vst1q_f32(y0.add(4), c10);
                vst1q_f32(y0.add(8), c20);
                vst1q_f32(y0.add(12), c30);
                vst1q_f32(y1, c01);
                vst1q_f32(y1.add(4), c11);
                vst1q_f32(y1.add(8), c21);
                vst1q_f32(y1.add(12), c31);
                vst1q_f32(y2, c02);
                vst1q_f32(y2.add(4), c12);
                vst1q_f32(y2.add(8), c22);
                vst1q_f32(y2.add(12), c32);
            }
        } else if rem == 2 {
            let yb = y_col0.add(b * out_stride);
            let y0 = yb;
            let y1 = yb.add(out_stride);
            let (mut c00, mut c01) = if ACC {
                (vld1q_f32(y0), vld1q_f32(y1))
            } else {
                (z, z)
            };
            let (mut c10, mut c11) = if ACC {
                (vld1q_f32(y0.add(4)), vld1q_f32(y1.add(4)))
            } else {
                (z, z)
            };
            let (mut c20, mut c21) = if ACC {
                (vld1q_f32(y0.add(8)), vld1q_f32(y1.add(8)))
            } else {
                (z, z)
            };
            let (mut c30, mut c31) = if ACC {
                (vld1q_f32(y0.add(12)), vld1q_f32(y1.add(12)))
            } else {
                (z, z)
            };
            let mut p0 = wp0;
            let mut p1 = wp1;
            let mut xp = xp_all.add(b * k);
            let mut kk = 0;
            while kk + 2 <= k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let w2 = vld1q_f32(p1);
                let w3 = vld1q_f32(p1.add(4));
                let xv = vld1_f32(xp);
                c00 = vfmaq_lane_f32::<0>(c00, w0, xv);
                c10 = vfmaq_lane_f32::<0>(c10, w1, xv);
                c20 = vfmaq_lane_f32::<0>(c20, w2, xv);
                c30 = vfmaq_lane_f32::<0>(c30, w3, xv);
                c01 = vfmaq_lane_f32::<1>(c01, w0, xv);
                c11 = vfmaq_lane_f32::<1>(c11, w1, xv);
                c21 = vfmaq_lane_f32::<1>(c21, w2, xv);
                c31 = vfmaq_lane_f32::<1>(c31, w3, xv);

                let w0 = vld1q_f32(p0.add(8));
                let w1 = vld1q_f32(p0.add(12));
                let w2 = vld1q_f32(p1.add(8));
                let w3 = vld1q_f32(p1.add(12));
                let xv = vld1_f32(xp.add(4));
                c00 = vfmaq_lane_f32::<0>(c00, w0, xv);
                c10 = vfmaq_lane_f32::<0>(c10, w1, xv);
                c20 = vfmaq_lane_f32::<0>(c20, w2, xv);
                c30 = vfmaq_lane_f32::<0>(c30, w3, xv);
                c01 = vfmaq_lane_f32::<1>(c01, w0, xv);
                c11 = vfmaq_lane_f32::<1>(c11, w1, xv);
                c21 = vfmaq_lane_f32::<1>(c21, w2, xv);
                c31 = vfmaq_lane_f32::<1>(c31, w3, xv);

                p0 = p0.add(16);
                p1 = p1.add(16);
                xp = xp.add(8);
                kk += 2;
            }
            if kk < k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let w2 = vld1q_f32(p1);
                let w3 = vld1q_f32(p1.add(4));
                let xv = vld1_f32(xp);
                c00 = vfmaq_lane_f32::<0>(c00, w0, xv);
                c10 = vfmaq_lane_f32::<0>(c10, w1, xv);
                c20 = vfmaq_lane_f32::<0>(c20, w2, xv);
                c30 = vfmaq_lane_f32::<0>(c30, w3, xv);
                c01 = vfmaq_lane_f32::<1>(c01, w0, xv);
                c11 = vfmaq_lane_f32::<1>(c11, w1, xv);
                c21 = vfmaq_lane_f32::<1>(c21, w2, xv);
                c31 = vfmaq_lane_f32::<1>(c31, w3, xv);
            }
            if has_bias {
                vst1q_f32(y0, vaddq_f32(c00, b0));
                vst1q_f32(y0.add(4), vaddq_f32(c10, b1));
                vst1q_f32(y0.add(8), vaddq_f32(c20, b2));
                vst1q_f32(y0.add(12), vaddq_f32(c30, b3));
                vst1q_f32(y1, vaddq_f32(c01, b0));
                vst1q_f32(y1.add(4), vaddq_f32(c11, b1));
                vst1q_f32(y1.add(8), vaddq_f32(c21, b2));
                vst1q_f32(y1.add(12), vaddq_f32(c31, b3));
            } else {
                vst1q_f32(y0, c00);
                vst1q_f32(y0.add(4), c10);
                vst1q_f32(y0.add(8), c20);
                vst1q_f32(y0.add(12), c30);
                vst1q_f32(y1, c01);
                vst1q_f32(y1.add(4), c11);
                vst1q_f32(y1.add(8), c21);
                vst1q_f32(y1.add(12), c31);
            }
        } else if rem == 1 {
            gemv_f32_neon_strip16::<ACC>(
                wp0,
                wp1,
                k,
                bias_after,
                tail1,
                y_col0.add(b * out_stride),
            );
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn gemm8x4_neon_strip<const ACC: bool>(
    wp: *const f32,
    k: usize,
    bias_after: *const f32,
    xp_all: *const f32,
    tail1: *const f32,
    n: usize,
    y_col0: *mut f32,
    out_stride: usize,
) {
    unsafe {
        let z = vdupq_n_f32(0.0);
        let has_bias = !bias_after.is_null();
        let (b0, b1) = if has_bias {
            (vld1q_f32(bias_after), vld1q_f32(bias_after.add(4)))
        } else {
            (z, z)
        };
        let mut b = 0;
        while b + 4 <= n {
            let yb = y_col0.add(b * out_stride);
            let y0 = yb;
            let y1 = yb.add(out_stride);
            let y2 = yb.add(2 * out_stride);
            let y3 = yb.add(3 * out_stride);
            let (mut c00, mut c01, mut c02, mut c03) = if ACC {
                (vld1q_f32(y0), vld1q_f32(y1), vld1q_f32(y2), vld1q_f32(y3))
            } else {
                (z, z, z, z)
            };
            let (mut c10, mut c11, mut c12, mut c13) = if ACC {
                (
                    vld1q_f32(y0.add(4)),
                    vld1q_f32(y1.add(4)),
                    vld1q_f32(y2.add(4)),
                    vld1q_f32(y3.add(4)),
                )
            } else {
                (z, z, z, z)
            };
            let mut p0 = wp;
            let mut xp = xp_all.add(b * k);
            for _ in 0..k {
                let w0 = vld1q_f32(p0);
                let w1 = vld1q_f32(p0.add(4));
                let xv = vld1q_f32(xp);
                c00 = vfmaq_laneq_f32::<0>(c00, w0, xv);
                c10 = vfmaq_laneq_f32::<0>(c10, w1, xv);
                c01 = vfmaq_laneq_f32::<1>(c01, w0, xv);
                c11 = vfmaq_laneq_f32::<1>(c11, w1, xv);
                c02 = vfmaq_laneq_f32::<2>(c02, w0, xv);
                c12 = vfmaq_laneq_f32::<2>(c12, w1, xv);
                c03 = vfmaq_laneq_f32::<3>(c03, w0, xv);
                c13 = vfmaq_laneq_f32::<3>(c13, w1, xv);
                p0 = p0.add(8);
                xp = xp.add(4);
            }
            if has_bias {
                vst1q_f32(y0, vaddq_f32(c00, b0));
                vst1q_f32(y0.add(4), vaddq_f32(c10, b1));
                vst1q_f32(y1, vaddq_f32(c01, b0));
                vst1q_f32(y1.add(4), vaddq_f32(c11, b1));
                vst1q_f32(y2, vaddq_f32(c02, b0));
                vst1q_f32(y2.add(4), vaddq_f32(c12, b1));
                vst1q_f32(y3, vaddq_f32(c03, b0));
                vst1q_f32(y3.add(4), vaddq_f32(c13, b1));
            } else {
                vst1q_f32(y0, c00);
                vst1q_f32(y0.add(4), c10);
                vst1q_f32(y1, c01);
                vst1q_f32(y1.add(4), c11);
                vst1q_f32(y2, c02);
                vst1q_f32(y2.add(4), c12);
                vst1q_f32(y3, c03);
                vst1q_f32(y3.add(4), c13);
            }
            b += 4;
        }
        let rem = n - b;
        if rem == 1 {
            let y0 = y_col0.add(b * out_stride);
            let (mut a0, mut a1) = if ACC {
                (vld1q_f32(y0), vld1q_f32(y0.add(4)))
            } else {
                (z, z)
            };
            let mut p0 = wp;
            for c in 0..k {
                let xv = *tail1.add(c);
                a0 = vfmaq_n_f32(a0, vld1q_f32(p0), xv);
                a1 = vfmaq_n_f32(a1, vld1q_f32(p0.add(4)), xv);
                p0 = p0.add(8);
            }
            if has_bias {
                a0 = vaddq_f32(a0, b0);
                a1 = vaddq_f32(a1, b1);
            }
            vst1q_f32(y0, a0);
            vst1q_f32(y0.add(4), a1);
        } else if rem > 0 {
            let yb = y_col0.add(b * out_stride);
            let mut c0 = [z; 4];
            let mut c1 = [z; 4];
            if ACC {
                for j in 0..rem {
                    let yj = yb.add(j * out_stride);
                    c0[j] = vld1q_f32(yj);
                    c1[j] = vld1q_f32(yj.add(4));
                }
            }
            let mut p0 = wp;
            let mut xp = xp_all.add(b * k);
            if rem == 2 {
                for _ in 0..k {
                    let w0 = vld1q_f32(p0);
                    let w1 = vld1q_f32(p0.add(4));
                    let xv = vld1_f32(xp);
                    c0[0] = vfmaq_lane_f32::<0>(c0[0], w0, xv);
                    c1[0] = vfmaq_lane_f32::<0>(c1[0], w1, xv);
                    c0[1] = vfmaq_lane_f32::<1>(c0[1], w0, xv);
                    c1[1] = vfmaq_lane_f32::<1>(c1[1], w1, xv);
                    p0 = p0.add(8);
                    xp = xp.add(4);
                }
            } else {
                for _ in 0..k {
                    let w0 = vld1q_f32(p0);
                    let w1 = vld1q_f32(p0.add(4));
                    let xv = vld1q_f32(xp);
                    c0[0] = vfmaq_laneq_f32::<0>(c0[0], w0, xv);
                    c1[0] = vfmaq_laneq_f32::<0>(c1[0], w1, xv);
                    c0[1] = vfmaq_laneq_f32::<1>(c0[1], w0, xv);
                    c1[1] = vfmaq_laneq_f32::<1>(c1[1], w1, xv);
                    c0[2] = vfmaq_laneq_f32::<2>(c0[2], w0, xv);
                    c1[2] = vfmaq_laneq_f32::<2>(c1[2], w1, xv);
                    p0 = p0.add(8);
                    xp = xp.add(4);
                }
            }
            for j in 0..rem {
                let yj = yb.add(j * out_stride);
                if has_bias {
                    vst1q_f32(yj, vaddq_f32(c0[j], b0));
                    vst1q_f32(yj.add(4), vaddq_f32(c1[j], b1));
                } else {
                    vst1q_f32(yj, c0[j]);
                    vst1q_f32(yj.add(4), c1[j]);
                }
            }
        }
    }
}

/// Packed 8-row panel f32 GEMM on aarch64 NEON.
/// When `n > 1 && n % 4 == 1`, `tail1` must point to the last unpacked input row (`k` floats)
/// and `xp_panel` only needs to contain the first `n - 1` packed columns.
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn gemm_f32_panel_neon(
    wp8: &[f32],
    mp: usize,
    k: usize,
    bias_after: Option<&[f32]>,
    xp_panel: &[f32],
    tail1: *const f32,
    n: usize,
    out: &mut [f32],
    out_stride: usize,
    accumulate: bool,
) {
    unsafe {
        let wp = wp8.as_ptr();
        let bp = bias_after.map_or(std::ptr::null(), |b| b.as_ptr());
        let xp = xp_panel.as_ptr();
        let op = out.as_mut_ptr();
        if n == 1 {
            let mut i = 0;
            while i + 16 <= mp {
                let b_ptr = if bp.is_null() { bp } else { bp.add(i) };
                if accumulate {
                    gemv_f32_neon_strip16::<true>(
                        wp.add(i * k),
                        wp.add((i + 8) * k),
                        k,
                        b_ptr,
                        xp,
                        op.add(i),
                    );
                } else {
                    gemv_f32_neon_strip16::<false>(
                        wp.add(i * k),
                        wp.add((i + 8) * k),
                        k,
                        b_ptr,
                        xp,
                        op.add(i),
                    );
                }
                i += 16;
            }
            if i < mp {
                let b_ptr = if bp.is_null() { bp } else { bp.add(i) };
                let (mut a0, mut a1) = if accumulate {
                    (vld1q_f32(op.add(i)), vld1q_f32(op.add(i + 4)))
                } else {
                    (vdupq_n_f32(0.0), vdupq_n_f32(0.0))
                };
                let mut p = wp.add(i * k);
                for c in 0..k {
                    let xv = *xp.add(c);
                    a0 = vfmaq_n_f32(a0, vld1q_f32(p), xv);
                    a1 = vfmaq_n_f32(a1, vld1q_f32(p.add(4)), xv);
                    p = p.add(8);
                }
                if !b_ptr.is_null() {
                    a0 = vaddq_f32(a0, vld1q_f32(b_ptr));
                    a1 = vaddq_f32(a1, vld1q_f32(b_ptr.add(4)));
                }
                vst1q_f32(op.add(i), a0);
                vst1q_f32(op.add(i + 4), a1);
            }
            return;
        }
        let mut i = 0;
        while i + 16 <= mp {
            let b_ptr = if bp.is_null() { bp } else { bp.add(i) };
            if accumulate {
                gemm16x4_neon_strip::<true>(
                    wp.add(i * k),
                    wp.add((i + 8) * k),
                    k,
                    b_ptr,
                    xp,
                    tail1,
                    n,
                    op.add(i),
                    out_stride,
                );
            } else {
                gemm16x4_neon_strip::<false>(
                    wp.add(i * k),
                    wp.add((i + 8) * k),
                    k,
                    b_ptr,
                    xp,
                    tail1,
                    n,
                    op.add(i),
                    out_stride,
                );
            }
            i += 16;
        }
        if i < mp {
            let b_ptr = if bp.is_null() { bp } else { bp.add(i) };
            if accumulate {
                gemm8x4_neon_strip::<true>(
                    wp.add(i * k),
                    k,
                    b_ptr,
                    xp,
                    tail1,
                    n,
                    op.add(i),
                    out_stride,
                );
            } else {
                gemm8x4_neon_strip::<false>(
                    wp.add(i * k),
                    k,
                    b_ptr,
                    xp,
                    tail1,
                    n,
                    op.add(i),
                    out_stride,
                );
            }
        }
    }
}

/// 4x4 float transpose helper for NEON B-panel packing.
#[target_feature(enable = "neon")]
pub unsafe fn pack_b4_neon(rows: &[*const f32], k: usize, dst: &mut [f32]) {
    unsafe {
        let n = rows.len();
        let dp = dst.as_mut_ptr();
        let mut b = 0;
        while b + 4 <= n {
            let (r0, r1, r2, r3) = (rows[b], rows[b + 1], rows[b + 2], rows[b + 3]);
            let panel = dp.add(b * k);
            let mut c = 0;
            while c + 4 <= k {
                let a0 = vld1q_f32(r0.add(c));
                let a1 = vld1q_f32(r1.add(c));
                let a2 = vld1q_f32(r2.add(c));
                let a3 = vld1q_f32(r3.add(c));
                let t0 = vtrn1q_f32(a0, a1);
                let t1 = vtrn2q_f32(a0, a1);
                let t2 = vtrn1q_f32(a2, a3);
                let t3 = vtrn2q_f32(a2, a3);
                let (u0, u1, u2, u3) = (
                    vreinterpretq_f64_f32(t0),
                    vreinterpretq_f64_f32(t1),
                    vreinterpretq_f64_f32(t2),
                    vreinterpretq_f64_f32(t3),
                );
                vst1q_f32(panel.add(c * 4), vreinterpretq_f32_f64(vtrn1q_f64(u0, u2)));
                vst1q_f32(
                    panel.add((c + 1) * 4),
                    vreinterpretq_f32_f64(vtrn1q_f64(u1, u3)),
                );
                vst1q_f32(
                    panel.add((c + 2) * 4),
                    vreinterpretq_f32_f64(vtrn2q_f64(u0, u2)),
                );
                vst1q_f32(
                    panel.add((c + 3) * 4),
                    vreinterpretq_f32_f64(vtrn2q_f64(u1, u3)),
                );
                c += 4;
            }
            while c < k {
                let d = panel.add(c * 4);
                *d = *r0.add(c);
                *d.add(1) = *r1.add(c);
                *d.add(2) = *r2.add(c);
                *d.add(3) = *r3.add(c);
                c += 1;
            }
            b += 4;
        }
        if b < n {
            let rem = n - b;
            let panel = dp.add(b * k);
            for c in 0..k {
                let d = panel.add(c * 4);
                for r in 0..rem {
                    *d.add(r) = *rows[b + r].add(c);
                }
                for r in rem..4 {
                    *d.add(r) = 0.0;
                }
            }
        }
    }
}

/// Evaluates 16 outputs of a 3x3 float conv patch (`k = 9`) from packed 8-row weights (`wp8`),
/// adding post-dot `bias`.
#[target_feature(enable = "neon")]
pub unsafe fn eval_conv3x3_16_neon(
    wp8: *const f32,
    bias: *const f32,
    v: &[f32; 9],
    out: &mut [f32; 16],
) {
    unsafe {
        let p0 = wp8;
        let p1 = wp8.add(8 * 9);
        let z = vdupq_n_f32(0.0);
        let (mut a0, mut a1, mut a2, mut a3) = (z, z, z, z);
        let v0 = vld1q_f32(v.as_ptr());
        a0 = vfmaq_laneq_f32::<0>(a0, vld1q_f32(p0), v0);
        a1 = vfmaq_laneq_f32::<0>(a1, vld1q_f32(p0.add(4)), v0);
        a2 = vfmaq_laneq_f32::<0>(a2, vld1q_f32(p1), v0);
        a3 = vfmaq_laneq_f32::<0>(a3, vld1q_f32(p1.add(4)), v0);
        a0 = vfmaq_laneq_f32::<1>(a0, vld1q_f32(p0.add(8)), v0);
        a1 = vfmaq_laneq_f32::<1>(a1, vld1q_f32(p0.add(12)), v0);
        a2 = vfmaq_laneq_f32::<1>(a2, vld1q_f32(p1.add(8)), v0);
        a3 = vfmaq_laneq_f32::<1>(a3, vld1q_f32(p1.add(12)), v0);
        a0 = vfmaq_laneq_f32::<2>(a0, vld1q_f32(p0.add(16)), v0);
        a1 = vfmaq_laneq_f32::<2>(a1, vld1q_f32(p0.add(20)), v0);
        a2 = vfmaq_laneq_f32::<2>(a2, vld1q_f32(p1.add(16)), v0);
        a3 = vfmaq_laneq_f32::<2>(a3, vld1q_f32(p1.add(20)), v0);
        a0 = vfmaq_laneq_f32::<3>(a0, vld1q_f32(p0.add(24)), v0);
        a1 = vfmaq_laneq_f32::<3>(a1, vld1q_f32(p0.add(28)), v0);
        a2 = vfmaq_laneq_f32::<3>(a2, vld1q_f32(p1.add(24)), v0);
        a3 = vfmaq_laneq_f32::<3>(a3, vld1q_f32(p1.add(28)), v0);

        let v1 = vld1q_f32(v.as_ptr().add(4));
        a0 = vfmaq_laneq_f32::<0>(a0, vld1q_f32(p0.add(32)), v1);
        a1 = vfmaq_laneq_f32::<0>(a1, vld1q_f32(p0.add(36)), v1);
        a2 = vfmaq_laneq_f32::<0>(a2, vld1q_f32(p1.add(32)), v1);
        a3 = vfmaq_laneq_f32::<0>(a3, vld1q_f32(p1.add(36)), v1);
        a0 = vfmaq_laneq_f32::<1>(a0, vld1q_f32(p0.add(40)), v1);
        a1 = vfmaq_laneq_f32::<1>(a1, vld1q_f32(p0.add(44)), v1);
        a2 = vfmaq_laneq_f32::<1>(a2, vld1q_f32(p1.add(40)), v1);
        a3 = vfmaq_laneq_f32::<1>(a3, vld1q_f32(p1.add(44)), v1);
        a0 = vfmaq_laneq_f32::<2>(a0, vld1q_f32(p0.add(48)), v1);
        a1 = vfmaq_laneq_f32::<2>(a1, vld1q_f32(p0.add(52)), v1);
        a2 = vfmaq_laneq_f32::<2>(a2, vld1q_f32(p1.add(48)), v1);
        a3 = vfmaq_laneq_f32::<2>(a3, vld1q_f32(p1.add(52)), v1);
        a0 = vfmaq_laneq_f32::<3>(a0, vld1q_f32(p0.add(56)), v1);
        a1 = vfmaq_laneq_f32::<3>(a1, vld1q_f32(p0.add(60)), v1);
        a2 = vfmaq_laneq_f32::<3>(a2, vld1q_f32(p1.add(56)), v1);
        a3 = vfmaq_laneq_f32::<3>(a3, vld1q_f32(p1.add(60)), v1);

        let v8 = v[8];
        a0 = vfmaq_n_f32(a0, vld1q_f32(p0.add(64)), v8);
        a1 = vfmaq_n_f32(a1, vld1q_f32(p0.add(68)), v8);
        a2 = vfmaq_n_f32(a2, vld1q_f32(p1.add(64)), v8);
        a3 = vfmaq_n_f32(a3, vld1q_f32(p1.add(68)), v8);

        let op = out.as_mut_ptr();
        vst1q_f32(op, vaddq_f32(a0, vld1q_f32(bias)));
        vst1q_f32(op.add(4), vaddq_f32(a1, vld1q_f32(bias.add(4))));
        vst1q_f32(op.add(8), vaddq_f32(a2, vld1q_f32(bias.add(8))));
        vst1q_f32(op.add(12), vaddq_f32(a3, vld1q_f32(bias.add(12))));
    }
}

/// Fused interior row kernel for `Conv3x3 -> Tanh -> Maxpool` (`no == 16`, `k == 9`) on aarch64 NEON.
/// For `sx == 3` (all standard Tesseract models), evaluates all 3 horizontal pixels simultaneously
/// so each weight tap is loaded once per 3 pixels and max-pooling stays in NEON registers.
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn conv3x3_16_interior_row_neon(
    wp8: *const f32,
    bias: *const f32,
    rm1: *const f32,
    r0: *const f32,
    rp1: *const f32,
    ox_start: usize,
    ox_end: usize,
    sx: usize,
    first_row: bool,
    row_max: *mut f32,
) {
    unsafe {
        let p0 = wp8;
        let p1 = wp8.add(8 * 9);
        let b0 = vld1q_f32(bias);
        let b1 = vld1q_f32(bias.add(4));
        let b2 = vld1q_f32(bias.add(8));
        let b3 = vld1q_f32(bias.add(12));
        let z = vdupq_n_f32(0.0);

        if sx == 3 {
            for ox in ox_start..ox_end {
                let x0 = ox * 3;
                let rm = row_max.add(ox * 16);
                let um1 = vld1q_f32(rm1.add(x0 - 1));
                let um1_4 = *rm1.add(x0 + 3);
                let u0 = vld1q_f32(r0.add(x0 - 1));
                let u0_4 = *r0.add(x0 + 3);
                let up1 = vld1q_f32(rp1.add(x0 - 1));
                let up1_4 = *rp1.add(x0 + 3);

                let (mut a0, mut a1, mut a2, mut a3) = (z, z, z, z);
                let (mut c0, mut c1, mut c2, mut c3) = (z, z, z, z);
                let (mut d0, mut d1, mut d2, mut d3) = (z, z, z, z);

                macro_rules! tap3_vec {
                    ($k:expr, $u:expr, $l0:literal, $l1:literal, $l2:literal) => {{
                        let w0 = vld1q_f32(p0.add($k * 8));
                        let w1 = vld1q_f32(p0.add($k * 8 + 4));
                        let w2 = vld1q_f32(p1.add($k * 8));
                        let w3 = vld1q_f32(p1.add($k * 8 + 4));
                        a0 = vfmaq_laneq_f32::<$l0>(a0, w0, $u);
                        a1 = vfmaq_laneq_f32::<$l0>(a1, w1, $u);
                        a2 = vfmaq_laneq_f32::<$l0>(a2, w2, $u);
                        a3 = vfmaq_laneq_f32::<$l0>(a3, w3, $u);
                        c0 = vfmaq_laneq_f32::<$l1>(c0, w0, $u);
                        c1 = vfmaq_laneq_f32::<$l1>(c1, w1, $u);
                        c2 = vfmaq_laneq_f32::<$l1>(c2, w2, $u);
                        c3 = vfmaq_laneq_f32::<$l1>(c3, w3, $u);
                        d0 = vfmaq_laneq_f32::<$l2>(d0, w0, $u);
                        d1 = vfmaq_laneq_f32::<$l2>(d1, w1, $u);
                        d2 = vfmaq_laneq_f32::<$l2>(d2, w2, $u);
                        d3 = vfmaq_laneq_f32::<$l2>(d3, w3, $u);
                    }};
                }
                macro_rules! tap3_tail {
                    ($k:expr, $u:expr, $s:expr) => {{
                        let w0 = vld1q_f32(p0.add($k * 8));
                        let w1 = vld1q_f32(p0.add($k * 8 + 4));
                        let w2 = vld1q_f32(p1.add($k * 8));
                        let w3 = vld1q_f32(p1.add($k * 8 + 4));
                        a0 = vfmaq_laneq_f32::<2>(a0, w0, $u);
                        a1 = vfmaq_laneq_f32::<2>(a1, w1, $u);
                        a2 = vfmaq_laneq_f32::<2>(a2, w2, $u);
                        a3 = vfmaq_laneq_f32::<2>(a3, w3, $u);
                        c0 = vfmaq_laneq_f32::<3>(c0, w0, $u);
                        c1 = vfmaq_laneq_f32::<3>(c1, w1, $u);
                        c2 = vfmaq_laneq_f32::<3>(c2, w2, $u);
                        c3 = vfmaq_laneq_f32::<3>(c3, w3, $u);
                        d0 = vfmaq_n_f32(d0, w0, $s);
                        d1 = vfmaq_n_f32(d1, w1, $s);
                        d2 = vfmaq_n_f32(d2, w2, $s);
                        d3 = vfmaq_n_f32(d3, w3, $s);
                    }};
                }

                tap3_vec!(0, um1, 0, 1, 2);
                tap3_vec!(1, u0, 0, 1, 2);
                tap3_vec!(2, up1, 0, 1, 2);
                tap3_vec!(3, um1, 1, 2, 3);
                tap3_vec!(4, u0, 1, 2, 3);
                tap3_vec!(5, up1, 1, 2, 3);
                tap3_tail!(6, um1, um1_4);
                tap3_tail!(7, u0, u0_4);
                tap3_tail!(8, up1, up1_4);

                let mut m0 = vaddq_f32(vmaxq_f32(vmaxq_f32(a0, c0), d0), b0);
                let mut m1 = vaddq_f32(vmaxq_f32(vmaxq_f32(a1, c1), d1), b1);
                let mut m2 = vaddq_f32(vmaxq_f32(vmaxq_f32(a2, c2), d2), b2);
                let mut m3 = vaddq_f32(vmaxq_f32(vmaxq_f32(a3, c3), d3), b3);
                if !first_row {
                    m0 = vmaxq_f32(vld1q_f32(rm), m0);
                    m1 = vmaxq_f32(vld1q_f32(rm.add(4)), m1);
                    m2 = vmaxq_f32(vld1q_f32(rm.add(8)), m2);
                    m3 = vmaxq_f32(vld1q_f32(rm.add(12)), m3);
                }
                vst1q_f32(rm, m0);
                vst1q_f32(rm.add(4), m1);
                vst1q_f32(rm.add(8), m2);
                vst1q_f32(rm.add(12), m3);
            }
            return;
        }

        for ox in ox_start..ox_end {
            let x0 = ox * sx;
            let rm = row_max.add(ox * 16);
            let (mut m0, mut m1, mut m2, mut m3) = if first_row {
                (z, z, z, z)
            } else {
                (
                    vld1q_f32(rm),
                    vld1q_f32(rm.add(4)),
                    vld1q_f32(rm.add(8)),
                    vld1q_f32(rm.add(12)),
                )
            };
            for px in x0..x0 + sx {
                let (mut a0, mut a1, mut a2, mut a3) = (z, z, z, z);
                macro_rules! tap1 {
                    ($k:expr, $ptr:expr) => {{
                        let s = *$ptr;
                        a0 = vfmaq_n_f32(a0, vld1q_f32(p0.add($k * 8)), s);
                        a1 = vfmaq_n_f32(a1, vld1q_f32(p0.add($k * 8 + 4)), s);
                        a2 = vfmaq_n_f32(a2, vld1q_f32(p1.add($k * 8)), s);
                        a3 = vfmaq_n_f32(a3, vld1q_f32(p1.add($k * 8 + 4)), s);
                    }};
                }
                tap1!(0, rm1.add(px - 1));
                tap1!(1, r0.add(px - 1));
                tap1!(2, rp1.add(px - 1));
                tap1!(3, rm1.add(px));
                tap1!(4, r0.add(px));
                tap1!(5, rp1.add(px));
                tap1!(6, rm1.add(px + 1));
                tap1!(7, r0.add(px + 1));
                tap1!(8, rp1.add(px + 1));
                a0 = vaddq_f32(a0, b0);
                a1 = vaddq_f32(a1, b1);
                a2 = vaddq_f32(a2, b2);
                a3 = vaddq_f32(a3, b3);
                if first_row && px == x0 {
                    (m0, m1, m2, m3) = (a0, a1, a2, a3);
                } else {
                    m0 = vmaxq_f32(m0, a0);
                    m1 = vmaxq_f32(m1, a1);
                    m2 = vmaxq_f32(m2, a2);
                    m3 = vmaxq_f32(m3, a3);
                }
            }
            vst1q_f32(rm, m0);
            vst1q_f32(rm.add(4), m1);
            vst1q_f32(rm.add(8), m2);
            vst1q_f32(rm.add(12), m3);
        }
    }
}
