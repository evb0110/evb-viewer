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

use crate::act::{Site, mul_add_at};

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

/// "panel" layout. `at(r, c)` = W[r][c] (r < m, c < k).
pub fn pack_panel(
    m: usize,
    mp: usize,
    k: usize,
    kq: usize,
    at: impl Fn(usize, usize) -> i8,
) -> Vec<i8> {
    let ng = kq / 4;
    let mut w = vec![0i8; mp * kq];
    for r in 0..m {
        let (pnl, rr) = (r / 16, r % 16);
        for c in 0..k {
            w[(pnl * ng + c / 4) * 64 + rr * 4 + c % 4] = at(r, c);
        }
    }
    w
}

/// "mmla" layout.
pub fn pack_mmla(
    m: usize,
    mp: usize,
    k: usize,
    kq: usize,
    at: impl Fn(usize, usize) -> i8,
) -> Vec<i8> {
    let kb = kq / 8;
    let mut w = vec![0i8; mp * kq];
    for r in 0..m {
        let (pnl, rr) = (r / 16, r % 16);
        for c in 0..k {
            w[((pnl * kb + c / 8) * 8 + rr / 2) * 16 + (rr % 2) * 8 + c % 8] = at(r, c);
        }
    }
    w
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
// f32: bit-exact accumulation order with Tesseract DotProductNEON (FAST_FLOAT, A64):
//   r0123 = Σ fma(u[8i..8i+4], v[..]) ; r4567 = Σ fma(u[8i+4..8i+8], v[..])   (each lane its own chain)
//   total = hsum(r0123) + hsum(r4567), hsum(a) = (a0+a1)+(a2+a3)  (faddp, faddp)
//   remaining k%8 elements use sequential `total += u*v` (fused depending on the compiler; act::Site::NeonDotTail4/NeonDotTail):
//   clang: group of 4 fmul + sequential fadd, remaining <4 fmadd; GCC: all fmadd — verified by disassembly
// Row/column blocks only add parallel chains; for each (row, column) the operation sequence is identical.

#[inline(always)]
unsafe fn tile_f32<const R: usize, const N: usize>(
    w: *const f32,
    kp: usize,
    k: usize,
    x: &[*const f32; N],
    out: &[*mut f32; N],
) {
    unsafe {
        let k8 = k / 8 * 8;
        let mut acc = [[[vdupq_n_f32(0.0); 2]; R]; N];
        let mut c = 0;
        while c < k8 {
            let xv: [[float32x4_t; 2]; N] =
                std::array::from_fn(|j| [vld1q_f32(x[j].add(c)), vld1q_f32(x[j].add(c + 4))]);
            for r in 0..R {
                let w0 = vld1q_f32(w.add(r * kp + c));
                let w1 = vld1q_f32(w.add(r * kp + c + 4));
                for j in 0..N {
                    acc[j][r][0] = vfmaq_f32(acc[j][r][0], w0, xv[j][0]);
                    acc[j][r][1] = vfmaq_f32(acc[j][r][1], w1, xv[j][1]);
                }
            }
            c += 8;
        }
        for j in 0..N {
            let mut t = [0f32; R];
            if R == 4 {
                let a = &acc[j];
                let h0 = vpaddq_f32(vpaddq_f32(a[0][0], a[1][0]), vpaddq_f32(a[2][0], a[3][0]));
                let h1 = vpaddq_f32(vpaddq_f32(a[0][1], a[1][1]), vpaddq_f32(a[2][1], a[3][1]));
                vst1q_f32(t.as_mut_ptr(), vaddq_f32(h0, h1));
            } else {
                for r in 0..R {
                    let hs = |v: float32x4_t| {
                        let p = vpaddq_f32(v, v);
                        vgetq_lane_f32::<0>(p) + vgetq_lane_f32::<1>(p)
                    };
                    t[r] = hs(acc[j][r][0]) + hs(acc[j][r][1]);
                }
            }
            for r in 0..R {
                let mut s = t[r];
                // Tail: depends on the compiler (act::Site::NeonDotTail4 / NeonDotTail). clang: group of 4
                // fmul + sequential fadd (no FMA), remaining <4 elements fmadd; GCC: all sequential fmadd.
                let k4 = k8 + (k - k8) / 4 * 4;
                for c in k8..k4 {
                    s = mul_add_at(Site::NeonDotTail4, s, *w.add(r * kp + c), *x[j].add(c));
                }
                for c in k4..k {
                    s = mul_add_at(Site::NeonDotTail, s, *w.add(r * kp + c), *x[j].add(c));
                }
                *out[j].add(r) = s;
            }
        }
    }
}

/// out[j*m + r] = DotProductNEON(W[r][0..k], x[j*kp ..][0..k])
#[target_feature(enable = "neon")]
pub unsafe fn gemm_f32_neon(
    w: &[f32],
    m: usize,
    k: usize,
    kp: usize,
    x: &[f32],
    n: usize,
    out: &mut [f32],
) {
    unsafe {
        let wp = w.as_ptr();
        let xp = x.as_ptr();
        let op = out.as_mut_ptr();
        let xc = |j: usize| xp.add(j * kp);
        let oc = |j: usize, r: usize| op.add(j * m + r);
        let mut r = 0;
        while r + 4 <= m {
            let wr = wp.add(r * kp);
            let mut j = 0;
            while j + 2 <= n {
                tile_f32::<4, 2>(wr, kp, k, &[xc(j), xc(j + 1)], &[oc(j, r), oc(j + 1, r)]);
                j += 2;
            }
            if j < n {
                tile_f32::<4, 1>(wr, kp, k, &[xc(j)], &[oc(j, r)]);
            }
            r += 4;
        }
        while r < m {
            for j in 0..n {
                tile_f32::<1, 1>(wp.add(r * kp), kp, k, &[xc(j)], &[oc(j, r)]);
            }
            r += 1;
        }
    }
}
