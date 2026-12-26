// Modified by EVB Viewer: WASM SIMD128 float32 panels.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/arch/intsimdmatrix.cpp, src/arch/simddetect.cpp,
// src/arch/dotproductsse.cpp, src/arch/dotproductavx.cpp, src/arch/dotproductfma.cpp,
// src/arch/dotproductavx512.cpp
//   (C) Copyright 2017, Google Inc.
//   (C) Copyright 2014, Google Inc.
//   (C) Copyright 2015, Google Inc.
//   (C) Copyright 2022
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! int8 x int8 -> int32 matrix multiplication. The results are EXACT (no overflow/saturation), so they are
//! bit-exact with Tesseract's IntSimdMatrix GEMV regardless of the addition order.
//!
//! Kernels:
//!  * VNNI (AVX512-VNNI, zmm): vpdpbusd(u8, i8). Input u = x + 128 (x ∈ `[-127,127]` -> `[1,255]`);
//!    sum(u*w) = sum(x*w) + 128*sum(w) -> the row sum is subtracted in advance. 64 MAC in one instruction.
//!  * AVX-VNNI (VEX, ymm; Alder Lake and later, without AVX-512): same math, 8-row ymm.
//!  * AVX2: widened to i16, k-pair interleave + vpmaddwd.
//!  * aarch64 (gemm_neon.rs): i8mm `smmla`, dotprod `sdot`, plain NEON `smull+sadalp`.
//!  * Scalar: k-pair layout, weights read sequentially (the compiler vectorizes).
//!
//! f32 (tessdata_best): the addition order of the `DotProduct` variant Tesseract selects for the CPU (NEON, AVX,
//! AVX512F, FMA, SSE, Generic) is imitated bit-exact ([`DotKind`], [`gemm_f32`]).
use std::sync::OnceLock;

use crate::act::{Site, mul_add_at};

#[cfg(target_arch = "aarch64")]
use crate::gemm_neon;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Isa {
    Scalar,
    /// x86_64 AVX2
    Avx2,
    /// x86_64 AVX512F+BW+VNNI
    Vnni512,
    /// x86_64 AVX2 + AVX-VNNI (VEX-encoded vpdpbusd, ymm)
    AvxVnni,
    /// aarch64 base NEON (ARMv8.0)
    Neon,
    /// aarch64 NEON + dotprod (sdot)
    NeonDot,
    /// aarch64 NEON + dotprod + i8mm (smmla)
    I8mm,
}

impl Isa {
    /// Can it run safely on this CPU?
    pub fn available(self) -> bool {
        match self {
            Isa::Scalar => true,
            #[cfg(target_arch = "x86_64")]
            Isa::Avx2 => is_x86_feature_detected!("avx2"),
            #[cfg(target_arch = "x86_64")]
            Isa::Vnni512 => {
                is_x86_feature_detected!("avx2")
                    && is_x86_feature_detected!("avx512f")
                    && is_x86_feature_detected!("avx512bw")
                    && is_x86_feature_detected!("avx512vnni")
            }
            #[cfg(target_arch = "x86_64")]
            Isa::AvxVnni => is_x86_feature_detected!("avx2") && is_x86_feature_detected!("avxvnni"),
            #[cfg(target_arch = "aarch64")]
            Isa::Neon => std::arch::is_aarch64_feature_detected!("neon"),
            #[cfg(target_arch = "aarch64")]
            Isa::NeonDot => {
                Isa::Neon.available() && std::arch::is_aarch64_feature_detected!("dotprod")
            }
            #[cfg(target_arch = "aarch64")]
            Isa::I8mm => {
                Isa::NeonDot.available() && std::arch::is_aarch64_feature_detected!("i8mm")
            }
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    /// The best kernel the CPU supports.
    /// On Apple M series smmla is not faster than sdot (M2 Pro measurement: GEMM 180 vs 207 GMAC/s, GEMV
    /// 77 vs 78-139) -> NeonDot is preferred there. On cores like Neoverse N2/V1/V2 smmla
    /// does twice the MAC per cycle -> I8mm comes first.
    pub fn detect() -> Isa {
        const ORDER: [Isa; 6] = if cfg!(target_vendor = "apple") {
            [
                Isa::Vnni512,
                Isa::AvxVnni,
                Isa::Avx2,
                Isa::NeonDot,
                Isa::I8mm,
                Isa::Neon,
            ]
        } else {
            [
                Isa::Vnni512,
                Isa::AvxVnni,
                Isa::Avx2,
                Isa::I8mm,
                Isa::NeonDot,
                Isa::Neon,
            ]
        };
        ORDER
            .into_iter()
            .find(|i| i.available())
            .unwrap_or(Isa::Scalar)
    }
}

pub fn isa() -> Isa {
    static I: OnceLock<Isa> = OnceLock::new();
    *I.get_or_init(Isa::detect)
}

/// A buffer whose first element is 64-byte aligned (cache-line / AVX-512 width): the packed weights are read
/// with full-width vector loads, and their speed must not depend on where the allocator happened to put them
/// (a 16- or 48-byte offset makes every 32-byte AVX2 load of a row group straddle two cache lines).
#[derive(Clone, Debug, Default)]
pub struct Aligned<T> {
    buf: Vec<T>,
    off: usize,
    len: usize,
}

impl<T: Copy + Default> Aligned<T> {
    /// `len` default (zero) elements.
    pub fn zeroed(len: usize) -> Self {
        let sz = std::mem::size_of::<T>().max(1);
        let buf = vec![T::default(); len + 64 / sz];
        let off = ((64 - buf.as_ptr() as usize % 64) % 64) / sz;
        Aligned { buf, off, len }
    }
    /// A 64-byte aligned copy of `v`.
    pub fn from_slice(v: &[T]) -> Self {
        let mut a = Self::zeroed(v.len());
        a.copy_from_slice(v);
        a
    }
}

impl<T> std::ops::Deref for Aligned<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.buf[self.off..self.off + self.len]
    }
}
impl<T> std::ops::DerefMut for Aligned<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.buf[self.off..self.off + self.len]
    }
}

pub struct PackedI8 {
    pub m: usize,
    pub k: usize,
    /// output stride (m rounded up to 16)
    pub mp: usize,
    isa: Isa,
    // On non-x86 architectures the VNNI fields stay empty.
    /// VNNI: w8[(g*mp + r)*4 + e] = W[r][4g+e]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    w8: Aligned<i8>,
    /// VNNI correction: 128 * row sum
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    corr: Aligned<i32>,
    /// AVX2/scalar: w16[(p*mp + r)*2 + e] = W[r][2p+e]
    w16: Aligned<i16>,
    /// aarch64: "panel" layout for Neon/NeonDot, "mmla" for I8mm (gemm_neon.rs)
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    wa: Aligned<i8>,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    kg: usize, // number of 4-groups (VNNI)
    kp2: usize, // number of 2-pairs (AVX2/scalar)
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    kq: usize, // aarch64: k rounded up to 16
}

impl PackedI8 {
    /// `src` is row-major, row length is `stride`, the columns used are [c0, c0+k)
    pub fn new(src: &[i8], m: usize, stride: usize, c0: usize, k: usize) -> Self {
        Self::with_isa_blocks(&[(src, m)], stride, c0, k, isa())
    }

    /// Pack vertically concatenated row-major weight blocks without first copying them into a
    /// temporary buffer. Each `(src, rows)` entry has row length `stride` and uses columns `[c0, c0+k)`.
    pub fn from_blocks(blocks: &[(&[i8], usize)], stride: usize, c0: usize, k: usize) -> Self {
        Self::with_isa_blocks(blocks, stride, c0, k, isa())
    }

    /// Pack for a specific kernel (tests/measurement). An ISA the CPU lacks falls back to scalar.
    pub fn with_isa(src: &[i8], m: usize, stride: usize, c0: usize, k: usize, isa: Isa) -> Self {
        Self::with_isa_blocks(&[(src, m)], stride, c0, k, isa)
    }

    /// Pack vertically concatenated row-major weight blocks for a specific kernel.
    pub fn with_isa_blocks(
        blocks: &[(&[i8], usize)],
        stride: usize,
        c0: usize,
        k: usize,
        isa: Isa,
    ) -> Self {
        let isa = if isa.available() { isa } else { Isa::Scalar };
        let m: usize = blocks.iter().map(|&(_, rows)| rows).sum();
        let mp = m.div_ceil(16) * 16;
        let kg = k.div_ceil(4);
        let kp2 = k.div_ceil(2);
        let kq = k.div_ceil(16) * 16;
        let (mut w8, mut corr, mut w16, mut wa) = (
            Aligned::default(),
            Aligned::default(),
            Aligned::default(),
            Aligned::default(),
        );
        match isa {
            Isa::Vnni512 | Isa::AvxVnni => {
                w8 = Aligned::zeroed(kg * mp * 4);
                corr = Aligned::zeroed(mp);
                let mut r = 0;
                for &(src, rows) in blocks {
                    for lr in 0..rows {
                        let row = &src[lr * stride + c0..lr * stride + c0 + k];
                        let mut sum = 0i32;
                        for (c, &v) in row.iter().enumerate() {
                            w8[((c / 4) * mp + r) * 4 + c % 4] = v;
                            sum += 128 * v as i32;
                        }
                        corr[r] = sum;
                        r += 1;
                    }
                }
            }
            #[cfg(target_arch = "aarch64")]
            Isa::I8mm => {
                wa = Aligned::zeroed(mp * kq);
                gemm_neon::pack_mmla_blocks_into(&mut wa, blocks, stride, c0, k, kq);
            }
            #[cfg(target_arch = "aarch64")]
            Isa::Neon | Isa::NeonDot => {
                wa = Aligned::zeroed(mp * kq);
                gemm_neon::pack_panel_blocks_into(&mut wa, blocks, stride, c0, k, kq);
            }
            _ => {
                w16 = Aligned::zeroed(kp2 * mp * 2);
                let mut r = 0;
                for &(src, rows) in blocks {
                    for lr in 0..rows {
                        let row = &src[lr * stride + c0..lr * stride + c0 + k];
                        for (c, &v) in row.iter().enumerate() {
                            w16[((c / 2) * mp + r) * 2 + c % 2] = v as i16;
                        }
                        r += 1;
                    }
                }
            }
        }
        let _ = &mut wa;
        Self {
            m,
            k,
            mp,
            isa,
            w8,
            corr,
            w16,
            wa,
            kg,
            kp2,
            kq,
        }
    }

    pub fn isa(&self) -> Isa {
        self.isa
    }
}

thread_local! {
    static XBUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `out[j*mp + r] = sum_k W[r][k] * x[j*xs + k]`  (j < n)
/// Version that writes the output without zeroing it (into uninit capacity): out = n*mp elements.
pub fn gemm_i8_into(a: &PackedI8, x: &[i8], xs: usize, n: usize, out: &mut Vec<i32>) {
    out.clear();
    out.reserve(n * a.mp);
    let spare = out.spare_capacity_mut();
    // SAFETY: MaybeUninit<i32> and i32 have the same layout; all kernels write the whole range [0, n*mp)
    // (including the padding rows: the padding weights are 0, so 0 is written).
    let sl = unsafe { std::slice::from_raw_parts_mut(spare.as_mut_ptr() as *mut i32, n * a.mp) };
    gemm_i8(a, x, xs, n, sl);
    unsafe { out.set_len(n * a.mp) };
}

pub fn gemm_i8(a: &PackedI8, x: &[i8], xs: usize, n: usize, out: &mut [i32]) {
    assert!(n == 0 || x.len() >= (n - 1) * xs + a.k);
    assert!(out.len() >= n * a.mp);
    if n == 0 {
        return;
    }
    XBUF.with(|_buffer| {
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        let mut b = _buffer.borrow_mut();
        match a.isa {
            #[cfg(target_arch = "x86_64")]
            Isa::Vnni512 | Isa::AvxVnni => {
                // u8 = x + 128, padded to 4 (pad value 128 => x=0)
                let kk = a.kg * 4;
                b.clear();
                b.reserve(n * kk);
                // padding without memset: each column is k bytes + 128 (x=0) padding
                for j in 0..n {
                    b.extend(x[j * xs..j * xs + a.k].iter().map(|&s| (s as u8) ^ 0x80));
                    b.extend(std::iter::repeat_n(128u8, kk - a.k));
                }
                // SAFETY: isa is selected only if the CPU supports it (with_isa/isa()).
                unsafe {
                    if a.isa == Isa::Vnni512 {
                        gemm_vnni512(a, &b, n, out)
                    } else {
                        gemm_avxvnni(a, &b, n, out)
                    }
                }
            }
            #[cfg(target_arch = "x86_64")]
            Isa::Avx2 => {
                let kk = a.kp2 * 2;
                b.clear();
                b.resize(n * kk * 2, 0);
                let x16 =
                    unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut i16, n * kk) };
                for j in 0..n {
                    for c in 0..a.k {
                        x16[j * kk + c] = x[j * xs + c] as i16;
                    }
                }
                unsafe { gemm_avx2(a, x16.as_ptr(), n, out) };
            }
            #[cfg(target_arch = "aarch64")]
            Isa::I8mm => {
                let xp = x.as_ptr();
                gemm_neon::pack_x_mmla(&mut b, a.k, a.kq, n, |j| unsafe { xp.add(j * xs) });
                // SAFETY: isa is I8mm only if the CPU has i8mm (with_isa/isa()).
                unsafe { gemm_neon::gemm_mmla(&a.wa, a.mp, a.kq, &b, n, out) };
            }
            #[cfg(target_arch = "aarch64")]
            Isa::Neon | Isa::NeonDot => {
                // The kernel reads kq bytes from each column. Since the weights in [k, kq) are 0, the
                // values of the x bytes there do not affect the result (0 * x = 0, integer) -> as long as they
                // are readable, x is used in place. Only the last columns that would go past the end of x are
                // copied into a zero-padded buffer.
                let nd = if x.len() >= a.kq {
                    ((x.len() - a.kq) / xs.max(1) + 1).min(n)
                } else {
                    0
                };
                let nd = if xs == 0 {
                    if x.len() >= a.kq { n } else { 0 }
                } else {
                    nd
                };
                b.clear();
                b.resize((n - nd) * a.kq, 0);
                for j in nd..n {
                    let d = &mut b[(j - nd) * a.kq..(j - nd) * a.kq + a.k];
                    // SAFETY: i8 and u8 have the same layout
                    d.copy_from_slice(unsafe {
                        &*(&x[j * xs..j * xs + a.k] as *const [i8] as *const [u8])
                    });
                }
                let (xp, bp) = (x.as_ptr(), b.as_ptr() as *const i8);
                let kq = a.kq;
                // SAFETY: for j < nd, j*xs + kq <= x.len(); the others are inside the buffer.
                let xcol = |j: usize| unsafe {
                    if j < nd {
                        xp.add(j * xs)
                    } else {
                        bp.add((j - nd) * kq)
                    }
                };
                // SAFETY: isa is selected only if the CPU supports it.
                unsafe {
                    if a.isa == Isa::NeonDot {
                        gemm_neon::gemm_dot(&a.wa, a.mp, a.kq, xcol, n, out)
                    } else {
                        gemm_neon::gemm_neon(&a.wa, a.mp, a.kq, xcol, n, out)
                    }
                }
            }
            Isa::Scalar => gemm_scalar(a, x, xs, n, out),
            #[allow(unreachable_patterns)]
            _ => unreachable!(
                "PackedI8 cannot be packed with an ISA unavailable on this architecture"
            ),
        }
    });
}

/// Scalar: k-pair outside, rows inside -> w16 is read sequentially, the inner loop vectorizes.
fn gemm_scalar(a: &PackedI8, x: &[i8], xs: usize, n: usize, out: &mut [i32]) {
    let mp = a.mp;
    for j in 0..n {
        let o = &mut out[j * mp..(j + 1) * mp];
        o.fill(0);
        let xj = &x[j * xs..j * xs + a.k];
        for p in 0..a.kp2 {
            let x0 = xj[2 * p] as i32;
            let x1 = if 2 * p + 1 < a.k {
                xj[2 * p + 1] as i32
            } else {
                0
            };
            let wr = &a.w16[p * mp * 2..(p + 1) * mp * 2];
            for (acc, w) in o.iter_mut().zip(wr.chunks_exact(2)) {
                *acc += w[0] as i32 * x0 + w[1] as i32 * x1;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw,avx512vnni")]
#[allow(unsafe_op_in_unsafe_fn)] // the body is entirely pointer/intrinsic operations
unsafe fn gemm_vnni512(a: &PackedI8, xu: &[u8], n: usize, out: &mut [i32]) {
    use std::arch::x86_64::*;
    let (mp, kg) = (a.mp, a.kg);
    let wp = a.w8.as_ptr() as *const i32;
    let xp = xu.as_ptr() as *const i32;
    let op = out.as_mut_ptr();
    const R: usize = 4; // panel: 4 zmm = 64 outputs
    let mut rb = 0;
    while rb < mp {
        let nreg = ((mp - rb) / 16).min(R);
        let corr: [__m512i; R] = std::array::from_fn(|q| {
            if q < nreg {
                _mm512_loadu_si512(a.corr.as_ptr().add(rb + q * 16) as *const _)
            } else {
                _mm512_setzero_si512()
            }
        });
        let mut j = 0;
        while j < n {
            let two = j + 1 < n;
            let x0 = xp.add(j * kg);
            let x1 = if two { xp.add((j + 1) * kg) } else { x0 };
            let mut a0 = [_mm512_setzero_si512(); R];
            let mut a1 = [_mm512_setzero_si512(); R];
            for g in 0..kg {
                let xa = _mm512_set1_epi32(*x0.add(g));
                let xb = _mm512_set1_epi32(*x1.add(g));
                let wr = wp.add(g * mp + rb);
                for q in 0..nreg {
                    let w = _mm512_loadu_si512(wr.add(q * 16) as *const _);
                    a0[q] = _mm512_dpbusd_epi32(a0[q], xa, w);
                    a1[q] = _mm512_dpbusd_epi32(a1[q], xb, w);
                }
            }
            for q in 0..nreg {
                _mm512_storeu_si512(
                    op.add(j * mp + rb + q * 16) as *mut _,
                    _mm512_sub_epi32(a0[q], corr[q]),
                );
                if two {
                    _mm512_storeu_si512(
                        op.add((j + 1) * mp + rb + q * 16) as *mut _,
                        _mm512_sub_epi32(a1[q], corr[q]),
                    );
                }
            }
            j += 2;
        }
        rb += nreg * 16;
    }
}

/// AVX-VNNI (VEX) tile: R ymm row registers (8 rows each) x C columns, all accumulators independent
/// (integer: exact in any order). `xp`: u8 columns as i32 groups of 4 (`kg` per column).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn avxvnni_tile<const R: usize, const C: usize>(
    wp: *const i32,
    mp: usize,
    rb: usize,
    kg: usize,
    xp: *const i32,
    j: usize,
    corr: *const i32,
    op: *mut i32,
) {
    use std::arch::x86_64::*;
    let mut acc = [[_mm256_setzero_si256(); R]; C];
    let wr0 = wp.add(rb);
    for g in 0..kg {
        let wr = wr0.add(g * mp);
        let xb: [__m256i; C] =
            std::array::from_fn(|c| _mm256_set1_epi32(*xp.add((j + c) * kg + g)));
        for i in 0..R {
            let w = _mm256_loadu_si256(wr.add(i * 8) as *const __m256i);
            for c in 0..C {
                acc[c][i] = _mm256_dpbusd_avx_epi32(acc[c][i], xb[c], w);
            }
        }
    }
    for i in 0..R {
        let cv = _mm256_loadu_si256(corr.add(rb + i * 8) as *const __m256i);
        for c in 0..C {
            _mm256_storeu_si256(
                op.add((j + c) * mp + rb + i * 8) as *mut __m256i,
                _mm256_sub_epi32(acc[c][i], cv),
            );
        }
    }
}

/// Row-panel / column-block shape of [`gemm_avxvnni`] for `n` columns: (row registers, columns).
/// Measured on Raptor Lake (i9-14900K) P- and E-cores: one column -> 8 row registers
/// (8 independent dpbusd chains hide the 5-cycle latency); several columns -> 6 x 2 (12 accumulators;
/// P-core 768x192: n=2 ~300, n=8 ~230, Wx GEMMs ~220-270 GMAC/s vs 4 x 2: 130-190).
#[cfg(target_arch = "x86_64")]
fn avxvnni_shape(n: usize) -> (usize, usize) {
    if n == 1 { (8, 1) } else { (6, 2) }
}

/// AVX-VNNI (VEX): ymm version of gemm_vnni512, tiled ([`avxvnni_tile`], [`avxvnni_shape`]).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,avxvnni")]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn gemm_avxvnni(a: &PackedI8, xu: &[u8], n: usize, out: &mut [i32]) {
    let (mp, kg) = (a.mp, a.kg);
    let wp = a.w8.as_ptr() as *const i32;
    let xp = xu.as_ptr() as *const i32;
    let op = out.as_mut_ptr();
    let corr = a.corr.as_ptr();
    let (rmax, cmax) = avxvnni_shape(n);
    macro_rules! tile {
        ($r:expr, $c:expr, $rb:expr, $j:expr) => {
            seq_macro_rc!($r, $c, avxvnni_tile, wp, mp, $rb, kg, xp, $j, corr, op)
        };
    }
    let mut rb = 0;
    while rb < mp {
        let r = ((mp - rb) / 8).min(rmax);
        let mut j = 0;
        while j < n {
            let c = (n - j).min(cmax);
            tile!(r, c, rb, j);
            j += c;
        }
        rb += r * 8;
    }
}

/// Dispatches `$f::<R, C>(args)` for runtime r in 1..=8, c in 1..=4.
#[cfg(target_arch = "x86_64")]
macro_rules! seq_macro_rc {
    ($r:expr, $c:expr, $f:ident, $($arg:expr),*) => {
        match ($r, $c) {
            (1, 1) => $f::<1, 1>($($arg),*), (1, 2) => $f::<1, 2>($($arg),*), (1, 3) => $f::<1, 3>($($arg),*), (1, 4) => $f::<1, 4>($($arg),*),
            (2, 1) => $f::<2, 1>($($arg),*), (2, 2) => $f::<2, 2>($($arg),*), (2, 3) => $f::<2, 3>($($arg),*), (2, 4) => $f::<2, 4>($($arg),*),
            (3, 1) => $f::<3, 1>($($arg),*), (3, 2) => $f::<3, 2>($($arg),*), (3, 3) => $f::<3, 3>($($arg),*), (3, 4) => $f::<3, 4>($($arg),*),
            (4, 1) => $f::<4, 1>($($arg),*), (4, 2) => $f::<4, 2>($($arg),*), (4, 3) => $f::<4, 3>($($arg),*), (4, 4) => $f::<4, 4>($($arg),*),
            (5, 1) => $f::<5, 1>($($arg),*), (5, 2) => $f::<5, 2>($($arg),*), (5, 3) => $f::<5, 3>($($arg),*), (5, 4) => $f::<5, 4>($($arg),*),
            (6, 1) => $f::<6, 1>($($arg),*), (6, 2) => $f::<6, 2>($($arg),*), (6, 3) => $f::<6, 3>($($arg),*), (6, 4) => $f::<6, 4>($($arg),*),
            (7, 1) => $f::<7, 1>($($arg),*), (7, 2) => $f::<7, 2>($($arg),*), (7, 3) => $f::<7, 3>($($arg),*), (7, 4) => $f::<7, 4>($($arg),*),
            (8, 1) => $f::<8, 1>($($arg),*), (8, 2) => $f::<8, 2>($($arg),*), (8, 3) => $f::<8, 3>($($arg),*), (8, 4) => $f::<8, 4>($($arg),*),
            _ => unreachable!("tile shape"),
        }
    };
}
#[cfg(target_arch = "x86_64")]
use seq_macro_rc;

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn gemm_avx2(a: &PackedI8, x16: *const i16, n: usize, out: &mut [i32]) {
    use std::arch::x86_64::*;
    let (mp, kp2) = (a.mp, a.kp2);
    let wp = a.w16.as_ptr() as *const i32;
    let xp = x16 as *const i32;
    let op = out.as_mut_ptr();
    let mut rb = 0;
    while rb < mp {
        let nreg = ((mp - rb) / 8).min(4);
        let mut j = 0;
        while j < n {
            let two = j + 1 < n;
            let x0 = xp.add(j * kp2);
            let x1 = if two { xp.add((j + 1) * kp2) } else { x0 };
            let mut a0 = [_mm256_setzero_si256(); 4];
            let mut a1 = [_mm256_setzero_si256(); 4];
            for p in 0..kp2 {
                let xa = _mm256_set1_epi32(*x0.add(p));
                let xb = _mm256_set1_epi32(*x1.add(p));
                let wr = wp.add(p * mp + rb);
                for q in 0..nreg {
                    let w = _mm256_loadu_si256(wr.add(q * 8) as *const __m256i);
                    a0[q] = _mm256_add_epi32(a0[q], _mm256_madd_epi16(w, xa));
                    a1[q] = _mm256_add_epi32(a1[q], _mm256_madd_epi16(w, xb));
                }
            }
            for q in 0..nreg {
                _mm256_storeu_si256(op.add(j * mp + rb + q * 8) as *mut __m256i, a0[q]);
                if two {
                    _mm256_storeu_si256(op.add((j + 1) * mp + rb + q * 8) as *mut __m256i, a1[q]);
                }
            }
            j += 2;
        }
        rb += nreg * 8;
    }
}

/// f32 matrix packed into SIMD row panels (`mp = m.next_multiple_of(8)`):
/// - `wasm32 + simd128`: 4-row panels `w[(r/4)*4*k + c*4 + (r%4)]` (for `4x8` / `8x4` / `gemv4`).
/// - native / scalar: 8-row panels `w[(r/8)*8*k + c*8 + (r%8)]` (for AVX `16x6` / NEON `16x4`).
pub struct PackedF32 {
    pub m: usize,
    pub mp: usize,
    pub k: usize,
    pub kp: usize,
    /// 64-byte aligned packed weight panels (`mp * k` elements).
    pub w: Aligned<f32>,
}
impl PackedF32 {
    pub fn new(src: &[f32], m: usize, stride: usize, c0: usize, k: usize) -> Self {
        Self::from_blocks(&[(src, m)], stride, c0, k)
    }

    /// Pack vertically concatenated row-major f32 weight blocks without first copying them into a
    /// temporary buffer. Each `(src, rows)` entry has row length `stride` and uses columns `[c0, c0+k)`.
    pub fn from_blocks(blocks: &[(&[f32], usize)], stride: usize, c0: usize, k: usize) -> Self {
        let m: usize = blocks.iter().map(|&(_, rows)| rows).sum();
        let mp = m.next_multiple_of(8);
        let kp = k.div_ceil(8) * 8;
        let mut w = Aligned::zeroed(mp * k);
        let mut r = 0;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            for &(src, rows) in blocks {
                for lr in 0..rows {
                    let base = (r / 4) * 4 * k + (r % 4);
                    let srow = &src[lr * stride + c0..lr * stride + c0 + k];
                    for (c, &val) in srow.iter().enumerate() {
                        w[base + c * 4] = val;
                    }
                    r += 1;
                }
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            for &(src, rows) in blocks {
                for lr in 0..rows {
                    let base = (r / 8) * 8 * k + (r % 8);
                    let srow = &src[lr * stride + c0..lr * stride + c0 + k];
                    for (c, &val) in srow.iter().enumerate() {
                        w[base + c * 8] = val;
                    }
                    r += 1;
                }
            }
        }
        Self { m, mp, k, kp, w }
    }
}

thread_local! {
    static FBUF: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
    static RBUF: std::cell::RefCell<Vec<*const f32>> = const { std::cell::RefCell::new(Vec::new()) };
}

// ---------------------------------------------------------------------------------------------
// f32 dot product (tessdata_best): the addition order of Tesseract's `DotProduct` variants, bit-exact.
//
// Tesseract `WeightMatrix::MatrixDotVector` (float) computes `DotProduct(w[i], u, k) + bias` for each output;
// it selects the `DotProduct` pointer according to the CPU in `SIMDDetect` (src/arch/simddetect.cpp):
//   x86: AVX-512F -> DotProductAVX512F, AVX2/AVX -> DotProductAVX, SSE4.1 -> DotProductSSE, otherwise Generic
//        (DotProductFMA is selected only with `dotproduct=fma`!)
//   aarch64: DotProductNEON
// Each variant sums in a different order; the scalar emulations below write that order bit-exact, and the SIMD
// kernels perform the same per-lane operations and pass the reduction through the same scalar code.

/// Tesseract's `DotProduct` variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotKind {
    /// DotProductGeneric (simddetect.cpp): sequential `total += u[k] * v[k]`
    Generic,
    /// DotProductSSE (dotproductsse.cpp, -msse4.1): 4 lanes mul+add, two `hadd`, sequential tail
    Sse,
    /// DotProductAVX (dotproductavx.cpp, -mavx): 8 lanes mul+add, `tmp[0]+...+tmp[7]`, sequential tail
    Avx,
    /// DotProductFMA (dotproductfma.cpp, -mfma): 16-blocks, 2x8 lanes FMA, `hadd`, fused tail
    Fma,
    /// DotProductAVX512F (dotproductavx512.cpp, -mavx512f): 16 lanes FMA, `_mm512_reduce_add_ps`
    /// (halving tree), fused tail
    Avx512,
    /// DotProductNEON (dotproductneon.cpp, FAST_FLOAT A64): 2x4 lanes FMA, faddp, compiler-dependent tail
    Neon,
}

impl DotKind {
    /// The automatic selection of Tesseract `SIMDDetect` for this CPU.
    pub fn detect() -> DotKind {
        #[cfg(target_arch = "aarch64")]
        {
            DotKind::Neon
        }
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx512f") {
                DotKind::Avx512
            } else if is_x86_feature_detected!("avx") {
                // AVX2 or only AVX: both are DotProductAVX
                DotKind::Avx
            } else if is_x86_feature_detected!("sse4.1") {
                DotKind::Sse
            } else {
                DotKind::Generic
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            DotKind::Generic
        }
    }

    /// Can the SIMD kernel run on this CPU? (If not, the scalar emulation is used; the result is the same.)
    pub fn simd_available(self) -> bool {
        match self {
            #[cfg(target_arch = "x86_64")]
            DotKind::Avx => is_x86_feature_detected!("avx"),
            #[cfg(target_arch = "x86_64")]
            DotKind::Fma => is_x86_feature_detected!("avx") && is_x86_feature_detected!("fma"),
            #[cfg(target_arch = "x86_64")]
            DotKind::Avx512 => is_x86_feature_detected!("avx512f"),
            #[cfg(target_arch = "aarch64")]
            DotKind::Neon => true,
            _ => false,
        }
    }
}

pub fn dot_kind() -> DotKind {
    static D: OnceLock<DotKind> = OnceLock::new();
    *D.get_or_init(DotKind::detect)
}

/// How the reference Tesseract build compiled the tail loop `result += *u++ * *v++` of
/// `DotProductFMA` / `DotProductAVX512F` (`rem = n % 16` elements). It depends on the compiler and on
/// the optimization level, so it is chosen at runtime ([`x86_tail`]). Verified by disassembly
/// (GCC 11–15, clang 18–21, Ubuntu 26.04 `libtesseract5` 5.5.0) and by bit-exact reference runs
/// (Skylake-SP AVX-512, i9-14900K `dotproduct=fma`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum X86Tail {
    /// clang (`-O2`/`-O3`): every element `vfmadd231ss` (single rounding).
    Fused,
    /// GCC `-O3` (Tesseract's cmake `Release`): if `rem >= 8` one 8-wide `vmulps` block whose products
    /// are added in order (unfused); DotProductFMA then also a 4-wide block if >= 4 remain (unfused);
    /// the remaining elements `vfmadd231ss` (fused).
    GccO3,
    /// GCC `-O2` (autotools build, distribution packages such as Debian/Ubuntu): vectorized the same way
    /// but nothing is contracted -> every product rounded separately; also MSVC (`/fp:precise`, not verified).
    Unfused,
}

impl X86Tail {
    /// Default for the compiler that builds Tesseract on this target ([`crate::act::CXX`]); for GCC the
    /// upstream cmake `Release` build (`-O3`) that `docker/build_tesseract.sh` and CI use.
    pub const DEFAULT: X86Tail = match crate::act::CXX {
        crate::act::Cxx::Clang => X86Tail::Fused,
        crate::act::Cxx::Gcc => X86Tail::GccO3,
        crate::act::Cxx::Msvc => X86Tail::Unfused,
    };

    /// `r` + the products `w[c] * x[c]` for `c in from..k` in Tesseract's order and rounding.
    /// `block4`: DotProductFMA (has the extra 4-wide block under GCC `-O3`).
    #[inline(always)]
    pub fn sum(self, mut r: f32, w: &[f32], x: &[f32], from: usize, k: usize, block4: bool) -> f32 {
        let mut c = from;
        match self {
            X86Tail::Fused => {}
            X86Tail::Unfused => {
                while c < k {
                    r += w[c] * x[c];
                    c += 1;
                }
            }
            X86Tail::GccO3 => {
                if k - c >= 8 {
                    for i in 0..8 {
                        r += w[c + i] * x[c + i];
                    }
                    c += 8;
                }
                if block4 && k - c >= 4 {
                    for i in 0..4 {
                        r += w[c + i] * x[c + i];
                    }
                    c += 4;
                }
            }
        }
        while c < k {
            r = w[c].mul_add(x[c], r);
            c += 1;
        }
        r
    }
}

pub fn x86_tail() -> X86Tail {
    X86Tail::DEFAULT
}

/// How the reference compiled the tail `result += *u++ * *v++` of DotProductAVX (`n % 8` elements) and
/// DotProductSSE (`n % 4`, or all `n < 4`). These files are compiled with `-mavx` / `-msse4.1`, which add no
/// FMA, so on an x86-64 (v1/v2) build the tail is never contracted ([`X86Tail::Unfused`]). On an x86-64-v3
/// build ([`crate::act::X86Level::V3`]; disassembly of Ubuntu 26.04 amd64v3 GCC 15.2, -O3) it is
/// vectorized like DotProductFMA's: a 4-wide `vmulps` block added in order when >= 4 remain, the rest
/// `vfmadd231ss` -> [`X86Tail::GccO3`] with its 4-wide block. The main loops are not contracted there either.
pub fn avx_sse_tail() -> X86Tail {
    if crate::act::fused(Site::X86DotTail) && crate::act::x86_level() == crate::act::X86Level::V3 {
        X86Tail::GccO3
    } else {
        X86Tail::Unfused
    }
}

/// The scalar emulation of the `kind` variant (by definition the same order as Tesseract).
pub fn dot_ref(kind: DotKind, u: &[f32], v: &[f32]) -> f32 {
    match kind {
        DotKind::Generic => dot_tess_generic(u, v),
        DotKind::Sse => dot_tess_sse(u, v),
        DotKind::Avx => dot_tess_avx(u, v),
        DotKind::Fma => dot_tess_fma(u, v),
        DotKind::Avx512 => dot_tess_avx512(u, v),
        DotKind::Neon => dot_tess_neon(u, v),
    }
}

/// DotProductGeneric: `for k: total += u[k] * v[k]` ([`Site::DotGeneric`]: fused on aarch64).
/// On x86-64-v3 GCC -O3 vectorizes the loop: 8-wide `vmulps` blocks and one 4-wide block added in order
/// (unfused), only the last `< 4` elements `vfmadd231ss`.
pub fn dot_tess_generic(u: &[f32], v: &[f32]) -> f32 {
    let n = u.len().min(v.len());
    let mut t = 0f32;
    let mut c = 0;
    if cfg!(target_arch = "x86_64")
        && crate::act::x86_level() == crate::act::X86Level::V3
        && crate::act::fused(Site::DotGeneric)
    {
        let n8 = n / 8 * 8;
        let unfused = if n - n8 >= 4 { n8 + 4 } else { n8 };
        while c < unfused {
            t += u[c] * v[c];
            c += 1;
        }
    }
    while c < n {
        t = mul_add_at(Site::DotGeneric, t, u[c], v[c]);
        c += 1;
    }
    t
}

/// DotProductSSE: the first group of 4 `sum = u*v`, then `sum += u*v` (4-wide), `hadd(hadd(sum, 0), 0)`
/// = (s0+s1)+(s2+s3), sequential tail ([`avx_sse_tail`]).
pub fn dot_tess_sse(u: &[f32], v: &[f32]) -> f32 {
    let n = u.len().min(v.len());
    let mut s = [0f32; 4];
    let mut off = 0;
    if n >= 4 {
        for l in 0..4 {
            s[l] = u[l] * v[l];
        }
        off = 4;
        while off + 4 <= n {
            for l in 0..4 {
                s[l] += u[off + l] * v[off + l];
            }
            off += 4;
        }
    }
    let r = (s[0] + s[1]) + (s[2] + s[3]);
    avx_sse_tail().sum(r, u, v, off, n, true)
}

/// The reduction of DotProductAVX: `tmp[0] + tmp[1] + ... + tmp[7]` (left to right)
#[inline(always)]
fn hsum_seq8(t: &[f32; 8]) -> f32 {
    ((((((t[0] + t[1]) + t[2]) + t[3]) + t[4]) + t[5]) + t[6]) + t[7]
}

/// DotProductAVX: 8 lanes `t += u*v` (separate mul + add, also on x86-64-v3), sequential horizontal sum,
/// sequential tail ([`avx_sse_tail`]).
pub fn dot_tess_avx(u: &[f32], v: &[f32]) -> f32 {
    let n = u.len().min(v.len());
    let q = n / 8 * 8;
    let mut t = [0f32; 8];
    for c in (0..q).step_by(8) {
        for l in 0..8 {
            t[l] += u[c + l] * v[c + l];
        }
    }
    avx_sse_tail().sum(hsum_seq8(&t), u, v, q, n, true)
}

/// `_mm256_hadd_ps(t0, t1)` + sequential sum (DotProductFMA)
#[inline(always)]
fn hadd_seq_fma(t0: &[f32; 8], t1: &[f32; 8]) -> f32 {
    let h = [
        t0[0] + t0[1],
        t0[2] + t0[3],
        t1[0] + t1[1],
        t1[2] + t1[3],
        t0[4] + t0[5],
        t0[6] + t0[7],
        t1[4] + t1[5],
        t1[6] + t1[7],
    ];
    hsum_seq8(&h)
}

/// DotProductFMA: in 16-blocks the first 8 -> t0, the second 8 -> t1 (fma), `hadd(t0, t1)`, sequential sum,
/// tail (< 16) `result += u*v` (compiler-dependent rounding: [`x86_tail`]).
pub fn dot_tess_fma(u: &[f32], v: &[f32]) -> f32 {
    dot_tess_fma_with(x86_tail(), u, v)
}

/// [`dot_tess_fma`] with an explicit tail mode.
pub fn dot_tess_fma_with(tail: X86Tail, u: &[f32], v: &[f32]) -> f32 {
    let n = u.len().min(v.len());
    let q = n / 16 * 16;
    let (mut t0, mut t1) = ([0f32; 8], [0f32; 8]);
    for c in (0..q).step_by(16) {
        for l in 0..8 {
            t0[l] = u[c + l].mul_add(v[c + l], t0[l]);
            t1[l] = u[c + 8 + l].mul_add(v[c + 8 + l], t1[l]);
        }
    }
    tail.sum(hadd_seq_fma(&t0, &t1), u, v, q, n, true)
}

/// `_mm512_reduce_add_ps` (GCC and clang headers): halving tree 16 -> 8 -> 4 -> 2 -> 1
#[inline(always)]
fn reduce16(t: &[f32; 16]) -> f32 {
    let s8: [f32; 8] = std::array::from_fn(|i| t[i + 8] + t[i]);
    let s4: [f32; 4] = std::array::from_fn(|i| s8[i + 4] + s8[i]);
    let s2 = [s4[0] + s4[2], s4[1] + s4[3]];
    s2[0] + s2[1]
}

/// DotProductAVX512F: 16 lanes fma, tree reduction, tail (< 16) `result += u*v`
/// (compiler-dependent rounding: [`x86_tail`]).
pub fn dot_tess_avx512(u: &[f32], v: &[f32]) -> f32 {
    dot_tess_avx512_with(x86_tail(), u, v)
}

/// [`dot_tess_avx512`] with an explicit tail mode.
pub fn dot_tess_avx512_with(tail: X86Tail, u: &[f32], v: &[f32]) -> f32 {
    let n = u.len().min(v.len());
    let q = n / 16 * 16;
    let mut t = [0f32; 16];
    for c in (0..q).step_by(16) {
        for l in 0..16 {
            t[l] = u[c + l].mul_add(v[c + l], t[l]);
        }
    }
    tail.sum(reduce16(&t), u, v, q, n, false)
}

/// Portable scalar equivalent of the Tesseract DotProductNEON (FAST_FLOAT, A64) addition order.
/// `mul_add` is a single-rounding FMA (bit-exact with fmadd/fmla on aarch64). The tail depends on the compiler:
/// [`Site::NeonDotTail4`] / [`Site::NeonDotTail`].
pub fn dot_tess_neon(u: &[f32], v: &[f32]) -> f32 {
    let n = u.len().min(v.len());
    let n8 = n / 8 * 8;
    let mut acc = [0f32; 8];
    for c in (0..n8).step_by(8) {
        for l in 0..8 {
            acc[l] = u[c + l].mul_add(v[c + l], acc[l]);
        }
    }
    let hs = |a: &[f32]| (a[0] + a[1]) + (a[2] + a[3]);
    let mut total = hs(&acc[..4]) + hs(&acc[4..]);
    // Tail: clang vectorizes groups of 4 as fmul + sequential fadd (no FMA), the rest fmadd;
    // GCC makes all of them sequential fmadd.
    let n4 = n8 + (n - n8) / 4 * 4;
    for c in n8..n4 {
        total = mul_add_at(Site::NeonDotTail4, total, u[c], v[c]);
    }
    for c in n4..n {
        total = mul_add_at(Site::NeonDotTail, total, u[c], v[c]);
    }
    total
}

/// Computes `out[j * out_stride + r] (+)= sum_c W[r][c] * rows[j][c]`, optionally adding
/// `bias_after[r]` AFTER the `k`-loop (`(sum_c w*x) + bias`, preserving sequential `k` rounding).
///
/// Preconditions:
/// - Every pointer in `rows` must be valid for reading `a.k` contiguous `f32` values.
/// - `out_stride >= a.mp` and `out.len() >= rows.len() * out_stride`.
/// - When `bias_after` is `Some(b)`, `b.len() >= a.mp`.
pub(crate) unsafe fn gemm_f32_rows(
    a: &PackedF32,
    bias_after: Option<&[f32]>,
    rows: &[*const f32],
    out: &mut [f32],
    out_stride: usize,
    accumulate: bool,
) {
    let n = rows.len();
    if n == 0 || a.mp == 0 {
        return;
    }
    assert!(out_stride >= a.mp && out.len() >= n * out_stride);
    if let Some(b) = bias_after {
        assert!(b.len() >= a.mp);
    }
    if a.k == 0 {
        for j in 0..n {
            let dst = &mut out[j * out_stride..j * out_stride + a.mp];
            if accumulate {
                if let Some(b) = bias_after {
                    for (d, &bv) in dst.iter_mut().zip(&b[..a.mp]) {
                        *d += bv;
                    }
                }
            } else if let Some(b) = bias_after {
                dst.copy_from_slice(&b[..a.mp]);
            } else {
                dst.fill(0.0);
            }
        }
        return;
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if n == 1 {
            // SAFETY: caller guarantees rows[0] has a.k floats; bounds checked above.
            let x0 = unsafe { std::slice::from_raw_parts(rows[0], a.k) };
            wasmf32::gemv4(&a.w, a.mp, a.k, bias_after, x0, out, accumulate);
            return;
        }
        FBUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let np = n.next_multiple_of(4);
            buf.resize(np * a.k, 0.0);
            unsafe { wasmf32::pack_b4_all(rows, a.k, &mut buf) };
            if accumulate {
                unsafe {
                    wasmf32::gemm8x4_all::<true>(
                        &a.w, a.mp, a.k, bias_after, &buf, n, out, out_stride,
                    )
                };
            } else {
                unsafe {
                    wasmf32::gemm8x4_all::<false>(
                        &a.w, a.mp, a.k, bias_after, &buf, n, out, out_stride,
                    )
                };
            }
        });
        return;
    }

    #[cfg(target_arch = "x86_64")]
    {
        let has_avx = is_x86_feature_detected!("avx");
        let has_fma = has_avx && is_x86_feature_detected!("fma");
        if has_avx {
            if n == 1 {
                let x0 = unsafe { std::slice::from_raw_parts(rows[0], a.k) };
                unsafe {
                    if has_fma {
                        x86f32::gemv8_fma(&a.w, a.mp, a.k, bias_after, x0, out, accumulate);
                    } else {
                        x86f32::gemv8_avx(&a.w, a.mp, a.k, bias_after, x0, out, accumulate);
                    }
                }
                return;
            }
            FBUF.with(|cell| {
                let mut buf = cell.borrow_mut();
                if n <= 4 {
                    buf.resize(4 * a.k, 0.0);
                    unsafe { x86f32::pack_b4_avx(rows, a.k, &mut buf) };
                    unsafe {
                        if has_fma {
                            x86f32::gemm_b4_fma(
                                &a.w, a.mp, a.k, bias_after, &buf, n, out, out_stride, accumulate,
                            );
                        } else {
                            x86f32::gemm_b4_avx(
                                &a.w, a.mp, a.k, bias_after, &buf, n, out, out_stride, accumulate,
                            );
                        }
                    }
                } else {
                    // Dispatch full 6-col blocks to gemm_b6, and small tails (1..=4) to gemv8/gemm_b4
                    // so we never waste 6-wide FMAs on zero-padded columns.
                    let rem = n % 6;
                    let n6 = if rem <= 4 { n - rem } else { n };
                    if n6 > 0 {
                        let np = n6.next_multiple_of(6);
                        buf.resize(np * a.k, 0.0);
                        unsafe { x86f32::pack_b6(&rows[..n6], a.k, &mut buf) };
                        unsafe {
                            if has_fma {
                                x86f32::gemm_b6_fma(
                                    &a.w, a.mp, a.k, bias_after, &buf, n6, out, out_stride,
                                    accumulate,
                                );
                            } else {
                                x86f32::gemm_b6_avx(
                                    &a.w, a.mp, a.k, bias_after, &buf, n6, out, out_stride,
                                    accumulate,
                                );
                            }
                        }
                    }
                    if n6 < n {
                        let tail = n - n6;
                        let out_tail = &mut out[n6 * out_stride..];
                        if tail == 1 {
                            let x0 = unsafe { std::slice::from_raw_parts(rows[n6], a.k) };
                            unsafe {
                                if has_fma {
                                    x86f32::gemv8_fma(
                                        &a.w, a.mp, a.k, bias_after, x0, out_tail, accumulate,
                                    );
                                } else {
                                    x86f32::gemv8_avx(
                                        &a.w, a.mp, a.k, bias_after, x0, out_tail, accumulate,
                                    );
                                }
                            }
                        } else {
                            buf.resize(4 * a.k, 0.0);
                            unsafe { x86f32::pack_b4_avx(&rows[n6..], a.k, &mut buf) };
                            unsafe {
                                if has_fma {
                                    x86f32::gemm_b4_fma(
                                        &a.w, a.mp, a.k, bias_after, &buf, tail, out_tail,
                                        out_stride, accumulate,
                                    );
                                } else {
                                    x86f32::gemm_b4_avx(
                                        &a.w, a.mp, a.k, bias_after, &buf, tail, out_tail,
                                        out_stride, accumulate,
                                    );
                                }
                            }
                        }
                    }
                }
            });
            return;
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        if n == 1 {
            let x0 = unsafe { std::slice::from_raw_parts(rows[0], a.k) };
            unsafe {
                gemm_neon::gemm_f32_panel_neon(
                    &a.w,
                    a.mp,
                    a.k,
                    bias_after,
                    x0,
                    std::ptr::null(),
                    1,
                    out,
                    out_stride,
                    accumulate,
                );
            }
            return;
        }
        FBUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let has_tail1 = n % 4 == 1;
            let n_pack = if has_tail1 { n - 1 } else { n };
            let tail1 = if has_tail1 {
                rows[n - 1]
            } else {
                std::ptr::null()
            };
            let np = n_pack.next_multiple_of(4);
            buf.resize(np * a.k, 0.0);
            unsafe {
                gemm_neon::pack_b4_neon(&rows[..n_pack], a.k, &mut buf);
                gemm_neon::gemm_f32_panel_neon(
                    &a.w, a.mp, a.k, bias_after, &buf, tail1, n, out, out_stride, accumulate,
                );
            }
        });
        return;
    }

    #[allow(unreachable_code)]
    gemm_f32_scalar(a, bias_after, rows, out, out_stride, accumulate);
}

/// Strided wrapper around [`gemm_f32_rows`]: `rows[j] = &x[j * xs .. j * xs + a.k]`.
pub fn gemm_f32_strided(
    a: &PackedF32,
    bias_after: Option<&[f32]>,
    x: &[f32],
    xs: usize,
    n: usize,
    out: &mut [f32],
    out_stride: usize,
    accumulate: bool,
) {
    if n == 0 || a.mp == 0 {
        return;
    }
    assert!(x.len() >= (n - 1) * xs + a.k);
    if n == 1 {
        let ptrs = [x.as_ptr()];
        // SAFETY: bounds checked above.
        unsafe { gemm_f32_rows(a, bias_after, &ptrs, out, out_stride, accumulate) };
        return;
    }
    RBUF.with(|cell| {
        let mut ptrs = cell.borrow_mut();
        ptrs.clear();
        ptrs.reserve(n);
        let base = x.as_ptr();
        for j in 0..n {
            // SAFETY: bounds checked above.
            ptrs.push(unsafe { base.add(j * xs) });
        }
        // SAFETY: bounds checked above.
        unsafe { gemm_f32_rows(a, bias_after, &ptrs, out, out_stride, accumulate) };
    });
}

/// Compatibility wrapper: `out[j*m + r] = W[r][0..k] · x[j*kp ..][0..k]`.
pub fn gemm_f32(a: &PackedF32, x: &[f32], n: usize, out: &mut [f32]) {
    if n == 0 || a.m == 0 {
        return;
    }
    assert!(x.len() >= n * a.kp && out.len() >= n * a.m);
    if a.m == a.mp {
        gemm_f32_strided(a, None, x, a.kp, n, out, a.mp, false);
    } else {
        let mut tmp = vec![0.0f32; n * a.mp];
        gemm_f32_strided(a, None, x, a.kp, n, &mut tmp, a.mp, false);
        for j in 0..n {
            out[j * a.m..(j + 1) * a.m].copy_from_slice(&tmp[j * a.mp..j * a.mp + a.m]);
        }
    }
}

/// Fast interior row kernel for fused `Conv3x3 -> Tanh -> Maxpool` (`a.m == 16`, `a.k == 9`),
/// eliminating per-pixel dispatch, stack patch copies, and scalar max loops.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn conv3x3_16_interior_row_native(
    a: &PackedF32,
    bias: &[f32],
    rm1: &[f32],
    r0: &[f32],
    rp1: &[f32],
    ox_start: usize,
    ox_end: usize,
    sx: usize,
    first_row: bool,
    row_max: &mut [f32],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if !is_x86_feature_detected!("avx") {
            return false;
        }
        // SAFETY: AVX (and FMA when branch taken) checked above; caller guarantees bounds.
        unsafe {
            if is_x86_feature_detected!("fma") {
                x86f32::conv3x3_16_interior_row_fma(
                    a.w.as_ptr(),
                    bias.as_ptr(),
                    rm1.as_ptr(),
                    r0.as_ptr(),
                    rp1.as_ptr(),
                    ox_start,
                    ox_end,
                    sx,
                    first_row,
                    row_max.as_mut_ptr(),
                );
            } else {
                x86f32::conv3x3_16_interior_row_avx(
                    a.w.as_ptr(),
                    bias.as_ptr(),
                    rm1.as_ptr(),
                    r0.as_ptr(),
                    rp1.as_ptr(),
                    ox_start,
                    ox_end,
                    sx,
                    first_row,
                    row_max.as_mut_ptr(),
                );
            }
        }
        return true;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is always available on aarch64; caller guarantees interior bounds.
        unsafe {
            gemm_neon::conv3x3_16_interior_row_neon(
                a.w.as_ptr(),
                bias.as_ptr(),
                rm1.as_ptr(),
                r0.as_ptr(),
                rp1.as_ptr(),
                ox_start,
                ox_end,
                sx,
                first_row,
                row_max.as_mut_ptr(),
            );
        }
        true
    }
}

/// Fast 16-output evaluation for fused `Conv3x3 -> Tanh -> Maxpool` (`a.m == 16`, `a.k == 9`).
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
pub(crate) fn eval_conv3x3_16_f32(a: &PackedF32, bias: &[f32], v: &[f32; 9], out: &mut [f32; 16]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx") {
        unsafe {
            if is_x86_feature_detected!("fma") {
                x86f32::eval_conv3x3_16_fma(a.w.as_ptr(), bias.as_ptr(), v, out);
            } else {
                x86f32::eval_conv3x3_16_avx(a.w.as_ptr(), bias.as_ptr(), v, out);
            }
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is always available on aarch64.
        unsafe { gemm_neon::eval_conv3x3_16_neon(a.w.as_ptr(), bias.as_ptr(), v, out) };
        return;
    }
    #[allow(unreachable_code)]
    gemm_f32_strided(a, Some(bias), v, 9, 1, out, 16, false);
}

#[allow(dead_code)]
fn gemm_f32_scalar(
    a: &PackedF32,
    bias_after: Option<&[f32]>,
    rows: &[*const f32],
    out: &mut [f32],
    out_stride: usize,
    accumulate: bool,
) {
    let (mp, k) = (a.mp, a.k);
    for (j, &rp) in rows.iter().enumerate() {
        // SAFETY: caller guarantees rp points to k floats.
        let xj = unsafe { std::slice::from_raw_parts(rp, k) };
        let oj = &mut out[j * out_stride..j * out_stride + mp];
        let mut i = 0;
        while i < mp {
            let mut acc = [0.0f32; 8];
            if accumulate {
                acc.copy_from_slice(&oj[i..i + 8]);
            }
            let wp = &a.w[i * k..(i + 8) * k];
            for (c, &xv) in xj.iter().enumerate() {
                let w = &wp[c * 8..c * 8 + 8];
                for r in 0..8 {
                    acc[r] += w[r] * xv;
                }
            }
            if let Some(b) = bias_after {
                for r in 0..8 {
                    acc[r] += b[i + r];
                }
            }
            oj[i..i + 8].copy_from_slice(&acc);
            i += 8;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// WASM SIMD128 packed 4-row panel + 4-col B-panel SGEMM kernels.
// Uses 4x8 (11 live v128 regs -> zero XMM spills on x86_64 V8, 8-col W reuse, zero shuffles),
// 8x4 for n <= 4, and 4x4 for partial tails <= 4. Post-dot bias preserves exact sequential order.

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(unsafe_op_in_unsafe_fn)]
mod wasmf32 {
    use core::arch::wasm32::*;

    #[inline(always)]
    fn fma4(a: v128, b: v128, acc: v128) -> v128 {
        f32x4_add(acc, f32x4_mul(a, b))
    }

    pub(super) unsafe fn pack_b4_all(rows: &[*const f32], k: usize, dst: &mut [f32]) {
        let n = rows.len();
        let dp = dst.as_mut_ptr();
        let mut b = 0;
        while b + 4 <= n {
            let panel = dp.add(b * k);
            let (r0, r1, r2, r3) = (rows[b], rows[b + 1], rows[b + 2], rows[b + 3]);
            let mut c = 0;
            while c + 4 <= k {
                let a0 = v128_load(r0.add(c).cast());
                let a1 = v128_load(r1.add(c).cast());
                let a2 = v128_load(r2.add(c).cast());
                let a3 = v128_load(r3.add(c).cast());
                let t0 = i32x4_shuffle::<0, 4, 1, 5>(a0, a1);
                let t1 = i32x4_shuffle::<0, 4, 1, 5>(a2, a3);
                let t2 = i32x4_shuffle::<2, 6, 3, 7>(a0, a1);
                let t3 = i32x4_shuffle::<2, 6, 3, 7>(a2, a3);
                v128_store(panel.add(c * 4).cast(), i64x2_shuffle::<0, 2>(t0, t1));
                v128_store(panel.add((c + 1) * 4).cast(), i64x2_shuffle::<1, 3>(t0, t1));
                v128_store(panel.add((c + 2) * 4).cast(), i64x2_shuffle::<0, 2>(t2, t3));
                v128_store(panel.add((c + 3) * 4).cast(), i64x2_shuffle::<1, 3>(t2, t3));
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
            let r0 = rows[b];
            let r1 = if rem > 1 {
                rows[b + 1]
            } else {
                std::ptr::null()
            };
            let r2 = if rem > 2 {
                rows[b + 2]
            } else {
                std::ptr::null()
            };
            for c in 0..k {
                let d = panel.add(c * 4);
                *d = *r0.add(c);
                *d.add(1) = if !r1.is_null() { *r1.add(c) } else { 0.0 };
                *d.add(2) = if !r2.is_null() { *r2.add(c) } else { 0.0 };
                *d.add(3) = 0.0;
            }
        }
    }

    #[inline(never)]
    pub(super) fn gemv4(
        wp4: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        x: &[f32],
        y: &mut [f32],
        accumulate: bool,
    ) {
        let wp_base = wp4.as_ptr();
        let bp = bias_after.map_or(std::ptr::null(), |b| b.as_ptr());
        let xp = x.as_ptr();
        let yp = y.as_mut_ptr();
        let z = f32x4_splat(0.0);
        unsafe {
            let mut i = 0;
            while i + 16 <= mp {
                let mut wp0 = wp_base.add(i * k);
                let mut wp1 = wp_base.add((i + 4) * k);
                let mut wp2 = wp_base.add((i + 8) * k);
                let mut wp3 = wp_base.add((i + 12) * k);
                let (mut a0, mut a1, mut a2, mut a3) = if accumulate {
                    (
                        v128_load(yp.add(i).cast()),
                        v128_load(yp.add(i + 4).cast()),
                        v128_load(yp.add(i + 8).cast()),
                        v128_load(yp.add(i + 12).cast()),
                    )
                } else {
                    (z, z, z, z)
                };
                let mut c = 0;
                while c + 2 <= k {
                    let vx0 = v128_load32_splat(xp.add(c).cast());
                    a0 = fma4(v128_load(wp0.cast()), vx0, a0);
                    a1 = fma4(v128_load(wp1.cast()), vx0, a1);
                    a2 = fma4(v128_load(wp2.cast()), vx0, a2);
                    a3 = fma4(v128_load(wp3.cast()), vx0, a3);

                    let vx1 = v128_load32_splat(xp.add(c + 1).cast());
                    a0 = fma4(v128_load(wp0.add(4).cast()), vx1, a0);
                    a1 = fma4(v128_load(wp1.add(4).cast()), vx1, a1);
                    a2 = fma4(v128_load(wp2.add(4).cast()), vx1, a2);
                    a3 = fma4(v128_load(wp3.add(4).cast()), vx1, a3);
                    wp0 = wp0.add(8);
                    wp1 = wp1.add(8);
                    wp2 = wp2.add(8);
                    wp3 = wp3.add(8);
                    c += 2;
                }
                if c < k {
                    let vx0 = v128_load32_splat(xp.add(c).cast());
                    a0 = fma4(v128_load(wp0.cast()), vx0, a0);
                    a1 = fma4(v128_load(wp1.cast()), vx0, a1);
                    a2 = fma4(v128_load(wp2.cast()), vx0, a2);
                    a3 = fma4(v128_load(wp3.cast()), vx0, a3);
                }
                if !bp.is_null() {
                    a0 = f32x4_add(a0, v128_load(bp.add(i).cast()));
                    a1 = f32x4_add(a1, v128_load(bp.add(i + 4).cast()));
                    a2 = f32x4_add(a2, v128_load(bp.add(i + 8).cast()));
                    a3 = f32x4_add(a3, v128_load(bp.add(i + 12).cast()));
                }
                v128_store(yp.add(i).cast(), a0);
                v128_store(yp.add(i + 4).cast(), a1);
                v128_store(yp.add(i + 8).cast(), a2);
                v128_store(yp.add(i + 12).cast(), a3);
                i += 16;
            }
            if i < mp {
                let mut wp0 = wp_base.add(i * k);
                let mut wp1 = wp_base.add((i + 4) * k);
                let (mut a0, mut a1) = if accumulate {
                    (v128_load(yp.add(i).cast()), v128_load(yp.add(i + 4).cast()))
                } else {
                    (z, z)
                };
                for c in 0..k {
                    let vx = v128_load32_splat(xp.add(c).cast());
                    a0 = fma4(v128_load(wp0.cast()), vx, a0);
                    a1 = fma4(v128_load(wp1.cast()), vx, a1);
                    wp0 = wp0.add(4);
                    wp1 = wp1.add(4);
                }
                if !bp.is_null() {
                    a0 = f32x4_add(a0, v128_load(bp.add(i).cast()));
                    a1 = f32x4_add(a1, v128_load(bp.add(i + 4).cast()));
                }
                v128_store(yp.add(i).cast(), a0);
                v128_store(yp.add(i + 4).cast(), a1);
            }
        }
    }

    /// 8x4 multi-panel SGEMM for all `n >= 2`: 11 live v128 regs (zero XMM spills on V8),
    /// 0.75 memory loads/MAC (vs 1.125 in 4x8), and half the X-panel scans while keeping the
    /// 8-row W panel (8 * k * 4 <= 16 KiB) resident in L1d across all `b` blocks.
    #[inline(never)]
    pub(super) unsafe fn gemm8x4_all<const ACC: bool>(
        wp4: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp_panel: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
    ) {
        let wp_base = wp4.as_ptr();
        let bp = bias_after.map_or(std::ptr::null(), |b| b.as_ptr());
        let has_bias = !bp.is_null();
        let xp_base = xp_panel.as_ptr();
        let yp = y.as_mut_ptr();
        let vzero = f32x4_splat(0.0);
        let mut i = 0;
        while i + 8 <= mp {
            let wp0_row = wp_base.add(i * k);
            let wp1_row = wp_base.add((i + 4) * k);
            let (b0, b1) = if has_bias {
                (v128_load(bp.add(i).cast()), v128_load(bp.add(i + 4).cast()))
            } else {
                (vzero, vzero)
            };
            let mut b = 0;
            while b < n {
                let rem = (n - b).min(4);
                let yb = yp.add(b * out_stride + i);
                let mut wp0 = wp0_row;
                let mut wp1 = wp1_row;
                let mut xp = xp_base.add(b * k);
                let (mut c00, mut c10, mut c01, mut c11, mut c02, mut c12, mut c03, mut c13) =
                    if ACC {
                        (
                            v128_load(yb.cast()),
                            v128_load(yb.add(4).cast()),
                            if rem > 1 {
                                v128_load(yb.add(out_stride).cast())
                            } else {
                                vzero
                            },
                            if rem > 1 {
                                v128_load(yb.add(out_stride + 4).cast())
                            } else {
                                vzero
                            },
                            if rem > 2 {
                                v128_load(yb.add(2 * out_stride).cast())
                            } else {
                                vzero
                            },
                            if rem > 2 {
                                v128_load(yb.add(2 * out_stride + 4).cast())
                            } else {
                                vzero
                            },
                            if rem > 3 {
                                v128_load(yb.add(3 * out_stride).cast())
                            } else {
                                vzero
                            },
                            if rem > 3 {
                                v128_load(yb.add(3 * out_stride + 4).cast())
                            } else {
                                vzero
                            },
                        )
                    } else {
                        (vzero, vzero, vzero, vzero, vzero, vzero, vzero, vzero)
                    };
                let mut c = 0;
                while c + 2 <= k {
                    let w0 = v128_load(wp0.cast());
                    let w1 = v128_load(wp1.cast());
                    let x0 = v128_load32_splat(xp.cast());
                    c00 = fma4(w0, x0, c00);
                    c10 = fma4(w1, x0, c10);
                    let x1 = v128_load32_splat(xp.add(1).cast());
                    c01 = fma4(w0, x1, c01);
                    c11 = fma4(w1, x1, c11);
                    let x2 = v128_load32_splat(xp.add(2).cast());
                    c02 = fma4(w0, x2, c02);
                    c12 = fma4(w1, x2, c12);
                    let x3 = v128_load32_splat(xp.add(3).cast());
                    c03 = fma4(w0, x3, c03);
                    c13 = fma4(w1, x3, c13);

                    let w0 = v128_load(wp0.add(4).cast());
                    let w1 = v128_load(wp1.add(4).cast());
                    let x0 = v128_load32_splat(xp.add(4).cast());
                    c00 = fma4(w0, x0, c00);
                    c10 = fma4(w1, x0, c10);
                    let x1 = v128_load32_splat(xp.add(5).cast());
                    c01 = fma4(w0, x1, c01);
                    c11 = fma4(w1, x1, c11);
                    let x2 = v128_load32_splat(xp.add(6).cast());
                    c02 = fma4(w0, x2, c02);
                    c12 = fma4(w1, x2, c12);
                    let x3 = v128_load32_splat(xp.add(7).cast());
                    c03 = fma4(w0, x3, c03);
                    c13 = fma4(w1, x3, c13);
                    wp0 = wp0.add(8);
                    wp1 = wp1.add(8);
                    xp = xp.add(8);
                    c += 2;
                }
                if c < k {
                    let w0 = v128_load(wp0.cast());
                    let w1 = v128_load(wp1.cast());
                    let x0 = v128_load32_splat(xp.cast());
                    c00 = fma4(w0, x0, c00);
                    c10 = fma4(w1, x0, c10);
                    let x1 = v128_load32_splat(xp.add(1).cast());
                    c01 = fma4(w0, x1, c01);
                    c11 = fma4(w1, x1, c11);
                    let x2 = v128_load32_splat(xp.add(2).cast());
                    c02 = fma4(w0, x2, c02);
                    c12 = fma4(w1, x2, c12);
                    let x3 = v128_load32_splat(xp.add(3).cast());
                    c03 = fma4(w0, x3, c03);
                    c13 = fma4(w1, x3, c13);
                }
                if has_bias {
                    c00 = f32x4_add(c00, b0);
                    c10 = f32x4_add(c10, b1);
                    c01 = f32x4_add(c01, b0);
                    c11 = f32x4_add(c11, b1);
                    c02 = f32x4_add(c02, b0);
                    c12 = f32x4_add(c12, b1);
                    c03 = f32x4_add(c03, b0);
                    c13 = f32x4_add(c13, b1);
                }
                v128_store(yb.cast(), c00);
                v128_store(yb.add(4).cast(), c10);
                if rem > 1 {
                    v128_store(yb.add(out_stride).cast(), c01);
                    v128_store(yb.add(out_stride + 4).cast(), c11);
                }
                if rem > 2 {
                    v128_store(yb.add(2 * out_stride).cast(), c02);
                    v128_store(yb.add(2 * out_stride + 4).cast(), c12);
                }
                if rem > 3 {
                    v128_store(yb.add(3 * out_stride).cast(), c03);
                    v128_store(yb.add(3 * out_stride + 4).cast(), c13);
                }
                b += 4;
            }
            i += 8;
        }
        if i < mp {
            let wp0_row = wp_base.add(i * k);
            let b0 = if has_bias {
                v128_load(bp.add(i).cast())
            } else {
                vzero
            };
            let mut b = 0;
            while b < n {
                let rem = (n - b).min(4);
                let yb = yp.add(b * out_stride + i);
                let mut wp0 = wp0_row;
                let mut xp = xp_base.add(b * k);
                let (mut c0, mut c1, mut c2, mut c3) = if ACC {
                    (
                        v128_load(yb.cast()),
                        if rem > 1 {
                            v128_load(yb.add(out_stride).cast())
                        } else {
                            vzero
                        },
                        if rem > 2 {
                            v128_load(yb.add(2 * out_stride).cast())
                        } else {
                            vzero
                        },
                        if rem > 3 {
                            v128_load(yb.add(3 * out_stride).cast())
                        } else {
                            vzero
                        },
                    )
                } else {
                    (vzero, vzero, vzero, vzero)
                };
                for _ in 0..k {
                    let w = v128_load(wp0.cast());
                    c0 = fma4(w, v128_load32_splat(xp.cast()), c0);
                    c1 = fma4(w, v128_load32_splat(xp.add(1).cast()), c1);
                    c2 = fma4(w, v128_load32_splat(xp.add(2).cast()), c2);
                    c3 = fma4(w, v128_load32_splat(xp.add(3).cast()), c3);
                    wp0 = wp0.add(4);
                    xp = xp.add(4);
                }
                if has_bias {
                    c0 = f32x4_add(c0, b0);
                    c1 = f32x4_add(c1, b0);
                    c2 = f32x4_add(c2, b0);
                    c3 = f32x4_add(c3, b0);
                }
                v128_store(yb.cast(), c0);
                if rem > 1 {
                    v128_store(yb.add(out_stride).cast(), c1);
                }
                if rem > 2 {
                    v128_store(yb.add(2 * out_stride).cast(), c2);
                }
                if rem > 3 {
                    v128_store(yb.add(3 * out_stride).cast(), c3);
                }
                b += 4;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// x86_64 AVX / AVX+FMA packed 8-row panel + B-panel SGEMM kernels (16x6 microkernel = 15 YMM regs).

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_op_in_unsafe_fn, clippy::needless_range_loop)]
mod x86f32 {
    use std::arch::x86_64::*;

    #[inline(always)]
    unsafe fn fma8<const FMA: bool>(w: __m256, x: __m256, acc: __m256) -> __m256 {
        if FMA {
            _mm256_fmadd_ps(w, x, acc)
        } else {
            _mm256_add_ps(acc, _mm256_mul_ps(w, x))
        }
    }

    #[target_feature(enable = "avx")]
    pub(super) unsafe fn pack_b4_avx(rows: &[*const f32], k: usize, dst: &mut [f32]) {
        let n = rows.len();
        let dp = dst.as_mut_ptr();
        let r0 = rows[0];
        let r1 = rows[1];
        let r2 = if n > 2 { rows[2] } else { std::ptr::null() };
        let r3 = if n > 3 { rows[3] } else { std::ptr::null() };
        let mut c = 0;
        if n == 4 {
            while c + 4 <= k {
                let mut a0 = _mm_loadu_ps(r0.add(c));
                let mut a1 = _mm_loadu_ps(r1.add(c));
                let mut a2 = _mm_loadu_ps(r2.add(c));
                let mut a3 = _mm_loadu_ps(r3.add(c));
                _MM_TRANSPOSE4_PS(&mut a0, &mut a1, &mut a2, &mut a3);
                _mm_storeu_ps(dp.add(c * 4), a0);
                _mm_storeu_ps(dp.add((c + 1) * 4), a1);
                _mm_storeu_ps(dp.add((c + 2) * 4), a2);
                _mm_storeu_ps(dp.add((c + 3) * 4), a3);
                c += 4;
            }
        }
        while c < k {
            let d = dp.add(c * 4);
            *d = *r0.add(c);
            *d.add(1) = *r1.add(c);
            *d.add(2) = if !r2.is_null() { *r2.add(c) } else { 0.0 };
            *d.add(3) = if !r3.is_null() { *r3.add(c) } else { 0.0 };
            c += 1;
        }
    }

    pub(super) unsafe fn pack_b6(rows: &[*const f32], k: usize, dst: &mut [f32]) {
        let n = rows.len();
        let dp = dst.as_mut_ptr();
        let mut b = 0;
        while b + 6 <= n {
            let panel = dp.add(b * k);
            let (r0, r1, r2, r3, r4, r5) = (
                rows[b],
                rows[b + 1],
                rows[b + 2],
                rows[b + 3],
                rows[b + 4],
                rows[b + 5],
            );
            for c in 0..k {
                let d = panel.add(c * 6);
                *d = *r0.add(c);
                *d.add(1) = *r1.add(c);
                *d.add(2) = *r2.add(c);
                *d.add(3) = *r3.add(c);
                *d.add(4) = *r4.add(c);
                *d.add(5) = *r5.add(c);
            }
            b += 6;
        }
        if b < n {
            let rem = n - b;
            let panel = dp.add(b * k);
            for c in 0..k {
                let d = panel.add(c * 6);
                for r in 0..rem {
                    *d.add(r) = *rows[b + r].add(c);
                }
                for r in rem..6 {
                    *d.add(r) = 0.0;
                }
            }
        }
    }

    #[inline(always)]
    unsafe fn gemv8_body<const FMA: bool>(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        x: &[f32],
        y: &mut [f32],
        accumulate: bool,
    ) {
        let wp_base = wp8.as_ptr();
        let bp = bias_after.map_or(std::ptr::null(), |b| b.as_ptr());
        let xp = x.as_ptr();
        let yp = y.as_mut_ptr();
        let z = _mm256_setzero_ps();
        let mut i = 0;
        while i + 32 <= mp {
            let mut wp0 = wp_base.add(i * k);
            let mut wp1 = wp_base.add((i + 8) * k);
            let mut wp2 = wp_base.add((i + 16) * k);
            let mut wp3 = wp_base.add((i + 24) * k);
            let (mut a0, mut a1, mut a2, mut a3) = if accumulate {
                (
                    _mm256_loadu_ps(yp.add(i)),
                    _mm256_loadu_ps(yp.add(i + 8)),
                    _mm256_loadu_ps(yp.add(i + 16)),
                    _mm256_loadu_ps(yp.add(i + 24)),
                )
            } else {
                (z, z, z, z)
            };
            let mut c = 0;
            while c + 2 <= k {
                let vx0 = _mm256_broadcast_ss(&*xp.add(c));
                a0 = fma8::<FMA>(_mm256_loadu_ps(wp0), vx0, a0);
                a1 = fma8::<FMA>(_mm256_loadu_ps(wp1), vx0, a1);
                a2 = fma8::<FMA>(_mm256_loadu_ps(wp2), vx0, a2);
                a3 = fma8::<FMA>(_mm256_loadu_ps(wp3), vx0, a3);

                let vx1 = _mm256_broadcast_ss(&*xp.add(c + 1));
                a0 = fma8::<FMA>(_mm256_loadu_ps(wp0.add(8)), vx1, a0);
                a1 = fma8::<FMA>(_mm256_loadu_ps(wp1.add(8)), vx1, a1);
                a2 = fma8::<FMA>(_mm256_loadu_ps(wp2.add(8)), vx1, a2);
                a3 = fma8::<FMA>(_mm256_loadu_ps(wp3.add(8)), vx1, a3);

                wp0 = wp0.add(16);
                wp1 = wp1.add(16);
                wp2 = wp2.add(16);
                wp3 = wp3.add(16);
                c += 2;
            }
            if c < k {
                let vx0 = _mm256_broadcast_ss(&*xp.add(c));
                a0 = fma8::<FMA>(_mm256_loadu_ps(wp0), vx0, a0);
                a1 = fma8::<FMA>(_mm256_loadu_ps(wp1), vx0, a1);
                a2 = fma8::<FMA>(_mm256_loadu_ps(wp2), vx0, a2);
                a3 = fma8::<FMA>(_mm256_loadu_ps(wp3), vx0, a3);
            }
            if !bp.is_null() {
                a0 = _mm256_add_ps(a0, _mm256_loadu_ps(bp.add(i)));
                a1 = _mm256_add_ps(a1, _mm256_loadu_ps(bp.add(i + 8)));
                a2 = _mm256_add_ps(a2, _mm256_loadu_ps(bp.add(i + 16)));
                a3 = _mm256_add_ps(a3, _mm256_loadu_ps(bp.add(i + 24)));
            }
            _mm256_storeu_ps(yp.add(i), a0);
            _mm256_storeu_ps(yp.add(i + 8), a1);
            _mm256_storeu_ps(yp.add(i + 16), a2);
            _mm256_storeu_ps(yp.add(i + 24), a3);
            i += 32;
        }
        while i < mp {
            let mut wp0 = wp_base.add(i * k);
            let mut a0 = if accumulate {
                _mm256_loadu_ps(yp.add(i))
            } else {
                z
            };
            for c in 0..k {
                let vx = _mm256_broadcast_ss(&*xp.add(c));
                a0 = fma8::<FMA>(_mm256_loadu_ps(wp0), vx, a0);
                wp0 = wp0.add(8);
            }
            if !bp.is_null() {
                a0 = _mm256_add_ps(a0, _mm256_loadu_ps(bp.add(i)));
            }
            _mm256_storeu_ps(yp.add(i), a0);
            i += 8;
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn gemm_b4_cols<const FMA: bool, const COLS: usize>(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp_panel: &[f32],
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        let wp_base = wp8.as_ptr();
        let bp = bias_after.map_or(std::ptr::null(), |b| b.as_ptr());
        let xp_base = xp_panel.as_ptr();
        let yp = y.as_mut_ptr();
        let z = _mm256_setzero_ps();
        let mut i = 0;
        while i + 16 <= mp {
            let mut wp0 = wp_base.add(i * k);
            let mut wp1 = wp_base.add((i + 8) * k);
            let mut xp = xp_base;
            let mut c0 = [z; COLS];
            let mut c1 = [z; COLS];
            if accumulate {
                for j in 0..COLS {
                    c0[j] = _mm256_loadu_ps(yp.add(j * out_stride + i));
                    c1[j] = _mm256_loadu_ps(yp.add(j * out_stride + i + 8));
                }
            }
            let mut c = 0;
            while c + 2 <= k {
                let w0 = _mm256_loadu_ps(wp0);
                let w1 = _mm256_loadu_ps(wp1);
                for j in 0..COLS {
                    let xv = _mm256_broadcast_ss(&*xp.add(j));
                    c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                    c1[j] = fma8::<FMA>(w1, xv, c1[j]);
                }
                let w0 = _mm256_loadu_ps(wp0.add(8));
                let w1 = _mm256_loadu_ps(wp1.add(8));
                for j in 0..COLS {
                    let xv = _mm256_broadcast_ss(&*xp.add(4 + j));
                    c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                    c1[j] = fma8::<FMA>(w1, xv, c1[j]);
                }
                wp0 = wp0.add(16);
                wp1 = wp1.add(16);
                xp = xp.add(8);
                c += 2;
            }
            if c < k {
                let w0 = _mm256_loadu_ps(wp0);
                let w1 = _mm256_loadu_ps(wp1);
                for j in 0..COLS {
                    let xv = _mm256_broadcast_ss(&*xp.add(j));
                    c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                    c1[j] = fma8::<FMA>(w1, xv, c1[j]);
                }
            }
            if !bp.is_null() {
                let b0 = _mm256_loadu_ps(bp.add(i));
                let b1 = _mm256_loadu_ps(bp.add(i + 8));
                for j in 0..COLS {
                    _mm256_storeu_ps(yp.add(j * out_stride + i), _mm256_add_ps(c0[j], b0));
                    _mm256_storeu_ps(yp.add(j * out_stride + i + 8), _mm256_add_ps(c1[j], b1));
                }
            } else {
                for j in 0..COLS {
                    _mm256_storeu_ps(yp.add(j * out_stride + i), c0[j]);
                    _mm256_storeu_ps(yp.add(j * out_stride + i + 8), c1[j]);
                }
            }
            i += 16;
        }
        if i < mp {
            let mut wp0 = wp_base.add(i * k);
            let mut xp = xp_base;
            let mut c0 = [z; COLS];
            if accumulate {
                for j in 0..COLS {
                    c0[j] = _mm256_loadu_ps(yp.add(j * out_stride + i));
                }
            }
            for _ in 0..k {
                let w0 = _mm256_loadu_ps(wp0);
                for j in 0..COLS {
                    let xv = _mm256_broadcast_ss(&*xp.add(j));
                    c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                }
                wp0 = wp0.add(8);
                xp = xp.add(4);
            }
            if !bp.is_null() {
                let b0 = _mm256_loadu_ps(bp.add(i));
                for j in 0..COLS {
                    _mm256_storeu_ps(yp.add(j * out_stride + i), _mm256_add_ps(c0[j], b0));
                }
            } else {
                for j in 0..COLS {
                    _mm256_storeu_ps(yp.add(j * out_stride + i), c0[j]);
                }
            }
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn gemm_b4_body<const FMA: bool>(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp_panel: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        match n {
            2 => {
                gemm_b4_cols::<FMA, 2>(wp8, mp, k, bias_after, xp_panel, y, out_stride, accumulate)
            }
            3 => {
                gemm_b4_cols::<FMA, 3>(wp8, mp, k, bias_after, xp_panel, y, out_stride, accumulate)
            }
            _ => {
                gemm_b4_cols::<FMA, 4>(wp8, mp, k, bias_after, xp_panel, y, out_stride, accumulate)
            }
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn gemm_b6_body<const FMA: bool>(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp_panel: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        let wp_base = wp8.as_ptr();
        let bp = bias_after.map_or(std::ptr::null(), |b| b.as_ptr());
        let xp_base = xp_panel.as_ptr();
        let yp = y.as_mut_ptr();
        let z = _mm256_setzero_ps();
        let has_bias = !bp.is_null();
        let mut i = 0;
        while i + 16 <= mp {
            let wp0_row = wp_base.add(i * k);
            let wp1_row = wp_base.add((i + 8) * k);
            let b0 = if has_bias {
                _mm256_loadu_ps(bp.add(i))
            } else {
                z
            };
            let b1 = if has_bias {
                _mm256_loadu_ps(bp.add(i + 8))
            } else {
                z
            };
            let mut b = 0;
            while b < n {
                let rem = (n - b).min(6);
                let yb = yp.add(b * out_stride + i);
                let mut wp0 = wp0_row;
                let mut wp1 = wp1_row;
                let mut xp = xp_base.add(b * k);
                let mut c0 = [z; 6];
                let mut c1 = [z; 6];
                if accumulate {
                    for j in 0..rem {
                        c0[j] = _mm256_loadu_ps(yb.add(j * out_stride));
                        c1[j] = _mm256_loadu_ps(yb.add(j * out_stride + 8));
                    }
                }
                let mut c = 0;
                while c + 2 <= k {
                    let w0 = _mm256_loadu_ps(wp0);
                    let w1 = _mm256_loadu_ps(wp1);
                    for j in 0..6 {
                        let xv = _mm256_broadcast_ss(&*xp.add(j));
                        c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                        c1[j] = fma8::<FMA>(w1, xv, c1[j]);
                    }
                    let w0 = _mm256_loadu_ps(wp0.add(8));
                    let w1 = _mm256_loadu_ps(wp1.add(8));
                    for j in 0..6 {
                        let xv = _mm256_broadcast_ss(&*xp.add(6 + j));
                        c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                        c1[j] = fma8::<FMA>(w1, xv, c1[j]);
                    }
                    wp0 = wp0.add(16);
                    wp1 = wp1.add(16);
                    xp = xp.add(12);
                    c += 2;
                }
                if c < k {
                    let w0 = _mm256_loadu_ps(wp0);
                    let w1 = _mm256_loadu_ps(wp1);
                    for j in 0..6 {
                        let xv = _mm256_broadcast_ss(&*xp.add(j));
                        c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                        c1[j] = fma8::<FMA>(w1, xv, c1[j]);
                    }
                }
                if has_bias {
                    for j in 0..rem {
                        _mm256_storeu_ps(yb.add(j * out_stride), _mm256_add_ps(c0[j], b0));
                        _mm256_storeu_ps(yb.add(j * out_stride + 8), _mm256_add_ps(c1[j], b1));
                    }
                } else {
                    for j in 0..rem {
                        _mm256_storeu_ps(yb.add(j * out_stride), c0[j]);
                        _mm256_storeu_ps(yb.add(j * out_stride + 8), c1[j]);
                    }
                }
                b += 6;
            }
            i += 16;
        }
        if i < mp {
            let wp0_row = wp_base.add(i * k);
            let b0 = if has_bias {
                _mm256_loadu_ps(bp.add(i))
            } else {
                z
            };
            let mut b = 0;
            while b < n {
                let rem = (n - b).min(6);
                let yb = yp.add(b * out_stride + i);
                let mut wp0 = wp0_row;
                let mut xp = xp_base.add(b * k);
                let mut c0 = [z; 6];
                if accumulate {
                    for j in 0..rem {
                        c0[j] = _mm256_loadu_ps(yb.add(j * out_stride));
                    }
                }
                for _ in 0..k {
                    let w0 = _mm256_loadu_ps(wp0);
                    for j in 0..6 {
                        let xv = _mm256_broadcast_ss(&*xp.add(j));
                        c0[j] = fma8::<FMA>(w0, xv, c0[j]);
                    }
                    wp0 = wp0.add(8);
                    xp = xp.add(6);
                }
                if has_bias {
                    for j in 0..rem {
                        _mm256_storeu_ps(yb.add(j * out_stride), _mm256_add_ps(c0[j], b0));
                    }
                } else {
                    for j in 0..rem {
                        _mm256_storeu_ps(yb.add(j * out_stride), c0[j]);
                    }
                }
                b += 6;
            }
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn conv3x3_16_interior_row_body<const FMA: bool>(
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
        let wp0 = wp8;
        let wp1 = wp8.add(8 * 9);
        let b0 = _mm256_loadu_ps(bias);
        let b1 = _mm256_loadu_ps(bias.add(8));
        let z = _mm256_setzero_ps();
        if sx == 3 {
            for ox in ox_start..ox_end {
                let x0 = ox * 3;
                let rm = row_max.add(ox * 16);
                let (mut a0, mut a1) = (z, z);
                let (mut c0, mut c1) = (z, z);
                let (mut d0, mut d1) = (z, z);
                macro_rules! tap3 {
                    ($k:expr, $base:expr, $off:expr) => {{
                        let w0 = _mm256_loadu_ps(wp0.add($k * 8));
                        let w1 = _mm256_loadu_ps(wp1.add($k * 8));
                        let v0 = _mm256_broadcast_ss(&*$base.add($off));
                        a0 = fma8::<FMA>(w0, v0, a0);
                        a1 = fma8::<FMA>(w1, v0, a1);
                        let v1 = _mm256_broadcast_ss(&*$base.add($off + 1));
                        c0 = fma8::<FMA>(w0, v1, c0);
                        c1 = fma8::<FMA>(w1, v1, c1);
                        let v2 = _mm256_broadcast_ss(&*$base.add($off + 2));
                        d0 = fma8::<FMA>(w0, v2, d0);
                        d1 = fma8::<FMA>(w1, v2, d1);
                    }};
                }
                tap3!(0, rm1, x0 - 1);
                tap3!(1, r0, x0 - 1);
                tap3!(2, rp1, x0 - 1);
                tap3!(3, rm1, x0);
                tap3!(4, r0, x0);
                tap3!(5, rp1, x0);
                tap3!(6, rm1, x0 + 1);
                tap3!(7, r0, x0 + 1);
                tap3!(8, rp1, x0 + 1);
                let mut m0 = _mm256_add_ps(_mm256_max_ps(_mm256_max_ps(a0, c0), d0), b0);
                let mut m1 = _mm256_add_ps(_mm256_max_ps(_mm256_max_ps(a1, c1), d1), b1);
                if !first_row {
                    m0 = _mm256_max_ps(_mm256_loadu_ps(rm), m0);
                    m1 = _mm256_max_ps(_mm256_loadu_ps(rm.add(8)), m1);
                }
                _mm256_storeu_ps(rm, m0);
                _mm256_storeu_ps(rm.add(8), m1);
            }
            return;
        }
        for ox in ox_start..ox_end {
            let x0 = ox * sx;
            let rm = row_max.add(ox * 16);
            let (mut m0, mut m1) = if first_row {
                (z, z)
            } else {
                (_mm256_loadu_ps(rm), _mm256_loadu_ps(rm.add(8)))
            };
            for px in x0..x0 + sx {
                let (mut a0, mut a1) = (z, z);
                macro_rules! tap {
                    ($k:expr, $ptr:expr) => {{
                        let vx = _mm256_broadcast_ss(&*$ptr);
                        a0 = fma8::<FMA>(_mm256_loadu_ps(wp0.add($k * 8)), vx, a0);
                        a1 = fma8::<FMA>(_mm256_loadu_ps(wp1.add($k * 8)), vx, a1);
                    }};
                }
                tap!(0, rm1.add(px - 1));
                tap!(1, r0.add(px - 1));
                tap!(2, rp1.add(px - 1));
                tap!(3, rm1.add(px));
                tap!(4, r0.add(px));
                tap!(5, rp1.add(px));
                tap!(6, rm1.add(px + 1));
                tap!(7, r0.add(px + 1));
                tap!(8, rp1.add(px + 1));
                a0 = _mm256_add_ps(a0, b0);
                a1 = _mm256_add_ps(a1, b1);
                if first_row && px == x0 {
                    m0 = a0;
                    m1 = a1;
                } else {
                    m0 = _mm256_max_ps(m0, a0);
                    m1 = _mm256_max_ps(m1, a1);
                }
            }
            _mm256_storeu_ps(rm, m0);
            _mm256_storeu_ps(rm.add(8), m1);
        }
    }

    #[target_feature(enable = "avx,fma")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn conv3x3_16_interior_row_fma(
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
        conv3x3_16_interior_row_body::<true>(
            wp8, bias, rm1, r0, rp1, ox_start, ox_end, sx, first_row, row_max,
        );
    }

    #[target_feature(enable = "avx")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn conv3x3_16_interior_row_avx(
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
        conv3x3_16_interior_row_body::<false>(
            wp8, bias, rm1, r0, rp1, ox_start, ox_end, sx, first_row, row_max,
        );
    }

    #[inline(always)]
    unsafe fn eval_conv3x3_16_body<const FMA: bool>(
        wp8: *const f32,
        bias: *const f32,
        v: &[f32; 9],
        out: &mut [f32; 16],
    ) {
        let wp0 = wp8;
        let wp1 = wp8.add(8 * 9);
        let z = _mm256_setzero_ps();
        let (mut a0, mut a1) = (z, z);
        for k in 0..9 {
            let vx = _mm256_broadcast_ss(&v[k]);
            a0 = fma8::<FMA>(_mm256_loadu_ps(wp0.add(k * 8)), vx, a0);
            a1 = fma8::<FMA>(_mm256_loadu_ps(wp1.add(k * 8)), vx, a1);
        }
        a0 = _mm256_add_ps(a0, _mm256_loadu_ps(bias));
        a1 = _mm256_add_ps(a1, _mm256_loadu_ps(bias.add(8)));
        _mm256_storeu_ps(out.as_mut_ptr(), a0);
        _mm256_storeu_ps(out.as_mut_ptr().add(8), a1);
    }

    #[target_feature(enable = "avx,fma")]
    pub(super) unsafe fn eval_conv3x3_16_fma(
        wp8: *const f32,
        bias: *const f32,
        v: &[f32; 9],
        out: &mut [f32; 16],
    ) {
        eval_conv3x3_16_body::<true>(wp8, bias, v, out);
    }
    #[target_feature(enable = "avx")]
    pub(super) unsafe fn eval_conv3x3_16_avx(
        wp8: *const f32,
        bias: *const f32,
        v: &[f32; 9],
        out: &mut [f32; 16],
    ) {
        eval_conv3x3_16_body::<false>(wp8, bias, v, out);
    }

    #[target_feature(enable = "avx,fma")]
    pub(super) unsafe fn gemv8_fma(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        x: &[f32],
        y: &mut [f32],
        accumulate: bool,
    ) {
        gemv8_body::<true>(wp8, mp, k, bias_after, x, y, accumulate);
    }
    #[target_feature(enable = "avx")]
    pub(super) unsafe fn gemv8_avx(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        x: &[f32],
        y: &mut [f32],
        accumulate: bool,
    ) {
        gemv8_body::<false>(wp8, mp, k, bias_after, x, y, accumulate);
    }
    #[target_feature(enable = "avx,fma")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn gemm_b4_fma(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        gemm_b4_body::<true>(wp8, mp, k, bias_after, xp, n, y, out_stride, accumulate);
    }
    #[target_feature(enable = "avx")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn gemm_b4_avx(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        gemm_b4_body::<false>(wp8, mp, k, bias_after, xp, n, y, out_stride, accumulate);
    }
    #[target_feature(enable = "avx,fma")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn gemm_b6_fma(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        gemm_b6_body::<true>(wp8, mp, k, bias_after, xp, n, y, out_stride, accumulate);
    }
    #[target_feature(enable = "avx")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn gemm_b6_avx(
        wp8: &[f32],
        mp: usize,
        k: usize,
        bias_after: Option<&[f32]>,
        xp: &[f32],
        n: usize,
        y: &mut [f32],
        out_stride: usize,
        accumulate: bool,
    ) {
        gemm_b6_body::<false>(wp8, mp, k, bias_after, xp, n, y, out_stride, accumulate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det_f32(seed: u64, n: usize) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
                ((s >> 40) as i32 - (1 << 23)) as f32 * (1.0 / (1 << 23) as f32)
            })
            .collect()
    }

    #[test]
    fn gemm_f32_rows_matches_scalar_all_tails() {
        let use_fma = {
            #[cfg(target_arch = "aarch64")]
            {
                true
            }
            #[cfg(target_arch = "x86_64")]
            {
                is_x86_feature_detected!("avx") && is_x86_feature_detected!("fma")
            }
            #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
            {
                false
            }
        };
        for &(m, k) in &[(16, 1), (24, 2), (16, 3), (24, 7), (32, 16), (40, 33)] {
            let weights = det_f32(0x1234_5678 ^ (m as u64 * 31 + k as u64), m * k);
            let a = PackedF32::new(&weights, m, k, 0, k);
            let bias = det_f32(0x9abc_def0 ^ (m as u64), a.mp);
            for n in 1..=17 {
                let x = det_f32(0x5555_aaaa ^ (n as u64 * 17 + k as u64), n * k);
                let ptrs: Vec<*const f32> = (0..n).map(|j| x[j * k..].as_ptr()).collect();
                let out_stride = a.mp + 3;
                for accumulate in [false, true] {
                    for use_bias in [false, true] {
                        let init = det_f32(0x7777_1111 ^ (n as u64), n * out_stride);
                        let mut got = init.clone();
                        let mut want = init;
                        let b = use_bias.then_some(bias.as_slice());
                        // SAFETY: each pointer in `ptrs` points to `k == a.k` contiguous floats.
                        unsafe {
                            gemm_f32_rows(&a, b, &ptrs, &mut got, out_stride, accumulate);
                        }
                        for j in 0..n {
                            let xj = &x[j * k..(j + 1) * k];
                            for r in 0..m {
                                let idx = j * out_stride + r;
                                let mut acc = if accumulate { want[idx] } else { 0.0 };
                                let wrow = &weights[r * k..(r + 1) * k];
                                for c in 0..k {
                                    acc = if use_fma {
                                        wrow[c].mul_add(xj[c], acc)
                                    } else {
                                        acc + wrow[c] * xj[c]
                                    };
                                }
                                if use_bias {
                                    acc += bias[r];
                                }
                                want[idx] = acc;
                            }
                        }
                        for j in 0..n {
                            for r in 0..m {
                                let idx = j * out_stride + r;
                                assert_eq!(
                                    got[idx].to_bits(),
                                    want[idx].to_bits(),
                                    "mismatch m={m} k={k} n={n} acc={accumulate} bias={use_bias} j={j} r={r}: got={} want={}",
                                    got[idx],
                                    want[idx],
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn conv3x3_16_interior_row_native_matches_scalar() {
        let weights = det_f32(0xfeed_face, 16 * 9);
        let a = PackedF32::new(&weights, 16, 9, 0, 9);
        let bias = det_f32(0xdead_beef, 16);
        for sx in [1usize, 2, 3, 4] {
            for w in [5usize, 11, 20, 65] {
                let ow = w / sx;
                let interior_end = ((w - 2) / sx).min(ow);
                let interior_start = 1usize;
                if interior_start >= interior_end {
                    continue;
                }
                let rm1 = det_f32(0x1111 ^ w as u64, w);
                let r0 = det_f32(0x2222 ^ w as u64, w);
                let rp1 = det_f32(0x3333 ^ w as u64, w);
                for first_row in [true, false] {
                    let init = det_f32(0x4444 ^ sx as u64, ow * 16);
                    let mut got = init.clone();
                    let mut want = init;
                    let ran = conv3x3_16_interior_row_native(
                        &a,
                        &bias,
                        &rm1,
                        &r0,
                        &rp1,
                        interior_start,
                        interior_end,
                        sx,
                        first_row,
                        &mut got,
                    );
                    if !ran {
                        continue;
                    }
                    let mut tmp = [0.0f32; 16];
                    for ox in interior_start..interior_end {
                        let x0 = ox * sx;
                        let rm = &mut want[ox * 16..(ox + 1) * 16];
                        for px in x0..x0 + sx {
                            let v = [
                                rm1[px - 1],
                                r0[px - 1],
                                rp1[px - 1],
                                rm1[px],
                                r0[px],
                                rp1[px],
                                rm1[px + 1],
                                r0[px + 1],
                                rp1[px + 1],
                            ];
                            eval_conv3x3_16_f32(&a, &bias, &v, &mut tmp);
                            if first_row && px == x0 {
                                rm.copy_from_slice(&tmp);
                            } else {
                                for (m, &val) in rm.iter_mut().zip(&tmp) {
                                    if *m < val {
                                        *m = val;
                                    }
                                }
                            }
                        }
                    }
                    for ox in interior_start..interior_end {
                        for c in 0..16 {
                            let idx = ox * 16 + c;
                            assert_eq!(
                                got[idx].to_bits(),
                                want[idx].to_bits(),
                                "conv3x3 mismatch sx={sx} w={w} first_row={first_row} ox={ox} c={c}: got={} want={}",
                                got[idx],
                                want[idx],
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn packed_i8_and_f32_from_blocks_match_concatenated_exact() {
        let stride = 37;
        let c0 = 5;
        let k = 23;
        let block_rows = [13usize, 7, 19, 11];
        let total_m: usize = block_rows.iter().sum();

        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_u64 = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };

        let i8_vecs: Vec<Vec<i8>> = block_rows
            .iter()
            .map(|&rows| {
                (0..rows * stride)
                    .map(|_| ((next_u64() >> 56) as i8).clamp(-127, 127))
                    .collect()
            })
            .collect();
        let mut i8_all = Vec::with_capacity(total_m * stride);
        for v in &i8_vecs {
            i8_all.extend_from_slice(v);
        }
        let i8_blocks: Vec<(&[i8], usize)> = i8_vecs
            .iter()
            .zip(block_rows)
            .map(|(v, r)| (v.as_slice(), r))
            .collect();

        let xs = k + 3;
        let max_n = 5usize;
        let x_i8: Vec<i8> = (0..max_n * xs)
            .map(|_| ((next_u64() >> 56) as i8).clamp(-127, 127))
            .collect();
        let raw_i8_row = |r: usize| -> &[i8] {
            let mut rem = r;
            for &(blk, rows) in &i8_blocks {
                if rem < rows {
                    return &blk[rem * stride + c0..rem * stride + c0 + k];
                }
                rem -= rows;
            }
            unreachable!()
        };
        let mut ref_i32 = vec![0i32; max_n * total_m];
        for j in 0..max_n {
            let xj = &x_i8[j * xs..j * xs + k];
            for r in 0..total_m {
                let wrow = raw_i8_row(r);
                ref_i32[j * total_m + r] = wrow
                    .iter()
                    .zip(xj)
                    .map(|(&w, &x)| w as i32 * x as i32)
                    .sum();
            }
        }

        let mut selected_available = Vec::new();
        for isa in [
            Isa::Scalar,
            Isa::Avx2,
            Isa::Vnni512,
            Isa::AvxVnni,
            Isa::Neon,
            Isa::NeonDot,
            Isa::I8mm,
        ] {
            let want = PackedI8::with_isa(&i8_all, total_m, stride, c0, k, isa);
            let got = PackedI8::with_isa_blocks(&i8_blocks, stride, c0, k, isa);
            let expected_isa = if isa.available() { isa } else { Isa::Scalar };
            assert_eq!(got.isa(), expected_isa);
            assert_eq!(want.isa(), expected_isa);
            assert_eq!(got.m, want.m);
            assert_eq!(got.mp, want.mp);
            assert_eq!(got.k, want.k);
            assert_eq!(&*got.w8, &*want.w8);
            assert_eq!(&*got.corr, &*want.corr);
            assert_eq!(&*got.w16, &*want.w16);
            assert_eq!(&*got.wa, &*want.wa);

            if isa.available() {
                selected_available.push(got.isa());
                for n in [1usize, max_n] {
                    let mut out = vec![i32::MIN; n * got.mp];
                    gemm_i8(&got, &x_i8, xs, n, &mut out);
                    for j in 0..n {
                        for r in 0..total_m {
                            assert_eq!(
                                out[j * got.mp + r],
                                ref_i32[j * total_m + r],
                                "i8 product mismatch isa={isa:?} n={n} j={j} r={r}",
                            );
                        }
                        for r in total_m..got.mp {
                            assert_eq!(
                                out[j * got.mp + r],
                                0,
                                "i8 padded row non-zero isa={isa:?} n={n} j={j} r={r}",
                            );
                        }
                    }
                }
            }
        }
        assert!(selected_available.contains(&Isa::Scalar));
        assert!(selected_available.contains(&Isa::detect()));
        #[cfg(target_arch = "aarch64")]
        assert!(selected_available.contains(&Isa::Neon));
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            assert!(selected_available.contains(&Isa::Avx2));
        }

        let f32_vecs: Vec<Vec<f32>> = block_rows
            .iter()
            .map(|&rows| {
                (0..rows * stride)
                    .map(|_| ((next_u64() >> 40) as f32 / (1u64 << 24) as f32) - 0.5)
                    .collect()
            })
            .collect();
        let mut f32_all = Vec::with_capacity(total_m * stride);
        for v in &f32_vecs {
            f32_all.extend_from_slice(v);
        }
        let f32_blocks: Vec<(&[f32], usize)> = f32_vecs
            .iter()
            .zip(block_rows)
            .map(|(v, r)| (v.as_slice(), r))
            .collect();
        let want_f = PackedF32::new(&f32_all, total_m, stride, c0, k);
        let got_f = PackedF32::from_blocks(&f32_blocks, stride, c0, k);
        assert_eq!(got_f.m, want_f.m);
        assert_eq!(got_f.mp, want_f.mp);
        assert_eq!(got_f.k, want_f.k);
        assert_eq!(got_f.kp, want_f.kp);
        for (a, b) in got_f.w.iter().zip(want_f.w.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }

        let use_fma = {
            #[cfg(target_arch = "aarch64")]
            {
                true
            }
            #[cfg(target_arch = "x86_64")]
            {
                is_x86_feature_detected!("avx") && is_x86_feature_detected!("fma")
            }
            #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
            {
                false
            }
        };
        let mut x_f32 = vec![0.0f32; max_n * got_f.kp];
        for j in 0..max_n {
            for c in 0..k {
                x_f32[j * got_f.kp + c] = ((next_u64() >> 40) as f32 / (1u64 << 24) as f32) - 0.5;
            }
        }
        let raw_f32_row = |r: usize| -> &[f32] {
            let mut rem = r;
            for &(blk, rows) in &f32_blocks {
                if rem < rows {
                    return &blk[rem * stride + c0..rem * stride + c0 + k];
                }
                rem -= rows;
            }
            unreachable!()
        };
        for n in [1usize, max_n] {
            let mut out_f = vec![f32::NAN; n * total_m];
            gemm_f32(&got_f, &x_f32, n, &mut out_f);
            for j in 0..n {
                let xj = &x_f32[j * got_f.kp..j * got_f.kp + k];
                for r in 0..total_m {
                    let wrow = raw_f32_row(r);
                    let mut ref_acc = 0.0f32;
                    for c in 0..k {
                        ref_acc = if use_fma {
                            wrow[c].mul_add(xj[c], ref_acc)
                        } else {
                            ref_acc + wrow[c] * xj[c]
                        };
                    }
                    assert_eq!(
                        out_f[j * total_m + r].to_bits(),
                        ref_acc.to_bits(),
                        "f32 product mismatch n={n} j={j} r={r}: got={} want={}",
                        out_f[j * total_m + r],
                        ref_acc,
                    );
                }
            }
        }
    }
}
