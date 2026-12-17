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
        Self::with_isa(src, m, stride, c0, k, isa())
    }

    /// Pack for a specific kernel (tests/measurement). An ISA the CPU lacks falls back to scalar.
    pub fn with_isa(src: &[i8], m: usize, stride: usize, c0: usize, k: usize, isa: Isa) -> Self {
        let isa = if isa.available() { isa } else { Isa::Scalar };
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
        let at = |r: usize, c: usize| src[r * stride + c0 + c];
        match isa {
            Isa::Vnni512 | Isa::AvxVnni => {
                w8 = Aligned::zeroed(kg * mp * 4);
                corr = Aligned::zeroed(mp);
                for r in 0..m {
                    for c in 0..k {
                        w8[((c / 4) * mp + r) * 4 + c % 4] = at(r, c);
                        corr[r] += 128 * at(r, c) as i32;
                    }
                }
            }
            #[cfg(target_arch = "aarch64")]
            Isa::I8mm => wa = Aligned::from_slice(&gemm_neon::pack_mmla(m, mp, k, kq, at)),
            #[cfg(target_arch = "aarch64")]
            Isa::Neon | Isa::NeonDot => {
                wa = Aligned::from_slice(&gemm_neon::pack_panel(m, mp, k, kq, at))
            }
            _ => {
                w16 = Aligned::zeroed(kp2 * mp * 2);
                for r in 0..m {
                    for c in 0..k {
                        w16[((c / 2) * mp + r) * 2 + c % 2] = at(r, c) as i16;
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

/// f32 matrix: M x Kp (padded to a multiple of 8), `out[n][m] = W[m]·x[n]`
pub struct PackedF32 {
    pub m: usize,
    pub k: usize,
    pub kp: usize,
    /// 64-byte aligned (see [`Aligned`])
    pub w: Aligned<f32>,
}
impl PackedF32 {
    pub fn new(src: &[f32], m: usize, stride: usize, c0: usize, k: usize) -> Self {
        let kp = k.div_ceil(8) * 8;
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let w = {
            let mut w = Aligned::zeroed(m * kp);
            for r in 0..m {
                w[r * kp..r * kp + k].copy_from_slice(&src[r * stride + c0..r * stride + c0 + k]);
            }
            w
        };
        // Transpose panels so each sample feeds four independent SIMD vectors.
        // Keep input order within each output, including the partial last panel.
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let w = {
            let mut packed = Aligned::zeroed(m.next_multiple_of(16) * k);
            for r in 0..m {
                let base = (r / 16) * 16 * k + r % 16;
                for c in 0..k {
                    packed[base + c * 16] = src[r * stride + c0 + c];
                }
            }
            packed
        };
        Self { m, k, kp, w }
    }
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

/// `out[j*m + r] = DotProduct(W[r][0..k], x[j*kp ..][0..k])`  — with the [`dot_kind`] variant, bit-exact.
pub fn gemm_f32(a: &PackedF32, x: &[f32], n: usize, out: &mut [f32]) {
    gemm_f32_with(dot_kind(), isa() != Isa::Scalar, a, x, n, out)
}

/// With a specific variant; if `simd` is false (or the CPU does not support it) the scalar emulation. The result is
/// the same in either case (the tests check this).
pub fn gemm_f32_with(
    kind: DotKind,
    simd: bool,
    a: &PackedF32,
    x: &[f32],
    n: usize,
    out: &mut [f32],
) {
    assert!(x.len() >= n * a.kp && out.len() >= n * a.m);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let _ = (kind, simd);
        if a.k == 0 {
            out[..n * a.m].fill(0.);
            return;
        }
        for (panel, weights) in a.w.chunks_exact(16 * a.k).enumerate() {
            let base = panel * 16;
            let count = (a.m - base).min(16);
            let mut j = 0;
            while j + 4 <= n {
                let mut sums = [[0.0; 16]; 4];
                let base_input = j * a.kp;
                let x0 = &x[base_input..base_input + a.k];
                let x1 = &x[base_input + a.kp..base_input + a.kp + a.k];
                let x2 = &x[base_input + 2 * a.kp..base_input + 2 * a.kp + a.k];
                let x3 = &x[base_input + 3 * a.kp..base_input + 3 * a.kp + a.k];
                for (k, w) in weights.chunks_exact(16).enumerate() {
                    for i in 0..16 {
                        sums[0][i] += x0[k] * w[i];
                        sums[1][i] += x1[k] * w[i];
                        sums[2][i] += x2[k] * w[i];
                        sums[3][i] += x3[k] * w[i];
                    }
                }
                for (offset, row) in sums.iter().enumerate() {
                    let dest = (j + offset) * a.m + base;
                    out[dest..dest + count].copy_from_slice(&row[..count]);
                }
                j += 4;
            }
            for j in j..n {
                let samples = &x[j * a.kp..j * a.kp + a.k];
                let mut sums = [0.0; 16];
                for (&sample, w) in samples.iter().zip(weights.chunks_exact(16)) {
                    for i in 0..16 {
                        sums[i] += sample * w[i];
                    }
                }
                let dest = j * a.m + base;
                out[dest..dest + count].copy_from_slice(&sums[..count]);
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if simd && kind.simd_available() {
            // SAFETY: simd_available() checked the CPU features; the bounds were checked above.
            match kind {
                #[cfg(target_arch = "aarch64")]
                DotKind::Neon => {
                    return unsafe { gemm_neon::gemm_f32_neon(&a.w, a.m, a.k, a.kp, x, n, out) };
                }
                // the x86-64-v3 tail shape has fused elements: needs FMA here, else the scalar emulation
                #[cfg(target_arch = "x86_64")]
                DotKind::Avx if avx_sse_tail() == X86Tail::Unfused => {
                    return unsafe { x86f32::gemm_avx(a, x, n, out) };
                }
                #[cfg(target_arch = "x86_64")]
                DotKind::Avx if is_x86_feature_detected!("fma") => {
                    return unsafe { x86f32::gemm_avx_v3(a, x, n, out) };
                }
                #[cfg(target_arch = "x86_64")]
                DotKind::Fma => return unsafe { x86f32::gemm_fma(a, x, n, out) },
                #[cfg(target_arch = "x86_64")]
                DotKind::Avx512 => return unsafe { x86f32::gemm_avx512(a, x, n, out) },
                _ => {}
            }
        }
        let (m, k, kp) = (a.m, a.k, a.kp);
        for j in 0..n {
            let xj = &x[j * kp..j * kp + k];
            for r in 0..m {
                out[j * m + r] = dot_ref(kind, &a.w[r * kp..r * kp + k], xj);
            }
        }
    }
}

/// x86 SIMD f32 kernels. Tiles of R rows x C columns (lines of a batch): the weight vectors loaded for a
/// k-chunk are reused for all C columns, and for one R-row block all n columns are processed before the
/// next block, so a weight block (R x kp floats, a few KB) stays in L1 while the columns pass over it —
/// the weight matrix is streamed from L2/L3/memory once per call instead of once per column.
/// Every (row, column) output keeps its own lane accumulators that perform exactly Tesseract's operations
/// in Tesseract's order; the reduction and tail go through the code of the scalar emulation -> the result is
/// bit-identical to the 1x1 tile and independent of R, C and n.
#[cfg(target_arch = "x86_64")]
#[allow(unsafe_op_in_unsafe_fn, clippy::needless_range_loop)]
mod x86f32 {
    use super::*;
    use std::arch::x86_64::*;

    /// DotProductAVX per-row tail of an x86-64 (v1/v2) build: `r += w*x`, never contracted
    #[inline(always)]
    unsafe fn tail(mut r: f32, w: *const f32, x: *const f32, from: usize, k: usize) -> f32 {
        for c in from..k {
            r += *w.add(c) * *x.add(c);
        }
        r
    }

    /// Row-block-outer, column-inner tiling. `$one::<R, C>(w, kp, x, k, tail) -> [[f32; R]; C]`
    /// (x: column j at `x + j * kp`).
    macro_rules! tiles {
        ($a:expr, $x:expr, $n:expr, $out:expr, $one:ident, $C:expr, $tl:expr) => {{
            let (m, k, kp, n) = ($a.m, $a.k, $a.kp, $n);
            let wp = $a.w.as_ptr();
            let xp = $x.as_ptr();
            let tl = $tl;
            let mut r = 0;
            while r < m {
                let full = r + 4 <= m;
                let mut j = 0;
                while j < n {
                    let wr = wp.add(r * kp);
                    let xj = xp.add(j * kp);
                    if j + $C <= n {
                        if full {
                            let res = $one::<4, { $C }>(wr, kp, xj, k, tl);
                            for c in 0..$C {
                                for i in 0..4 {
                                    $out[(j + c) * m + r + i] = res[c][i];
                                }
                            }
                        } else {
                            let res = $one::<1, { $C }>(wr, kp, xj, k, tl);
                            for c in 0..$C {
                                $out[(j + c) * m + r] = res[c][0];
                            }
                        }
                        j += $C;
                    } else {
                        if full {
                            let res = $one::<4, 1>(wr, kp, xj, k, tl);
                            for i in 0..4 {
                                $out[j * m + r + i] = res[0][i];
                            }
                        } else {
                            $out[j * m + r] = $one::<1, 1>(wr, kp, xj, k, tl)[0][0];
                        }
                        j += 1;
                    }
                }
                r += if full { 4 } else { 1 };
            }
        }};
    }

    #[inline(always)]
    unsafe fn avx_tile_body<const R: usize, const C: usize, const V3: bool>(
        w: *const f32,
        kp: usize,
        x: *const f32,
        k: usize,
    ) -> [[f32; R]; C] {
        let q = k / 8 * 8;
        let mut t = [[_mm256_setzero_ps(); R]; C];
        let mut c = 0;
        while c < q {
            let wv: [__m256; R] = std::array::from_fn(|i| _mm256_loadu_ps(w.add(i * kp + c)));
            for j in 0..C {
                let xv = _mm256_loadu_ps(x.add(j * kp + c));
                for i in 0..R {
                    t[j][i] = _mm256_add_ps(t[j][i], _mm256_mul_ps(wv[i], xv));
                }
            }
            c += 8;
        }
        std::array::from_fn(|j| {
            std::array::from_fn(|i| {
                let mut a = [0f32; 8];
                _mm256_storeu_ps(a.as_mut_ptr(), t[j][i]);
                if V3 {
                    let (wr, xr) = (
                        std::slice::from_raw_parts(w.add(i * kp), k),
                        std::slice::from_raw_parts(x.add(j * kp), k),
                    );
                    X86Tail::GccO3.sum(hsum_seq8(&a), wr, xr, q, k, true)
                } else {
                    tail(hsum_seq8(&a), w.add(i * kp), x.add(j * kp), q, k)
                }
            })
        })
    }

    /// DotProductAVX tile of an x86-64 (v1/v2) reference build (unfused tail).
    #[inline(always)]
    unsafe fn avx_tile<const R: usize, const C: usize>(
        w: *const f32,
        kp: usize,
        x: *const f32,
        k: usize,
        _tl: X86Tail,
    ) -> [[f32; R]; C] {
        avx_tile_body::<R, C, false>(w, kp, x, k)
    }

    /// DotProductAVX tile of an x86-64-v3 reference build ([`avx_sse_tail`]: 4-wide unfused block, fused rest).
    #[inline(always)]
    unsafe fn avx_tile_v3<const R: usize, const C: usize>(
        w: *const f32,
        kp: usize,
        x: *const f32,
        k: usize,
        _tl: X86Tail,
    ) -> [[f32; R]; C] {
        avx_tile_body::<R, C, true>(w, kp, x, k)
    }

    #[target_feature(enable = "avx")]
    pub(super) unsafe fn gemm_avx(a: &PackedF32, x: &[f32], n: usize, out: &mut [f32]) {
        // 4 rows x 2 columns: 8 accumulators + 4 weight + 1 x register (16 ymm)
        tiles!(a, x, n, out, avx_tile, 2, X86Tail::Unfused)
    }

    /// [`gemm_avx`] for an x86-64-v3 reference: same main loop, the tail per [`avx_sse_tail`] (hardware FMA).
    #[target_feature(enable = "avx,fma")]
    pub(super) unsafe fn gemm_avx_v3(a: &PackedF32, x: &[f32], n: usize, out: &mut [f32]) {
        tiles!(a, x, n, out, avx_tile_v3, 2, X86Tail::GccO3)
    }

    #[inline(always)]
    unsafe fn fma_tile<const R: usize, const C: usize>(
        w: *const f32,
        kp: usize,
        x: *const f32,
        k: usize,
        tl: X86Tail,
    ) -> [[f32; R]; C] {
        let q = k / 16 * 16;
        let mut t0 = [[_mm256_setzero_ps(); R]; C];
        let mut t1 = [[_mm256_setzero_ps(); R]; C];
        let mut c = 0;
        while c < q {
            for j in 0..C {
                let x0 = _mm256_loadu_ps(x.add(j * kp + c));
                let x1 = _mm256_loadu_ps(x.add(j * kp + c + 8));
                for i in 0..R {
                    t0[j][i] = _mm256_fmadd_ps(_mm256_loadu_ps(w.add(i * kp + c)), x0, t0[j][i]);
                    t1[j][i] =
                        _mm256_fmadd_ps(_mm256_loadu_ps(w.add(i * kp + c + 8)), x1, t1[j][i]);
                }
            }
            c += 16;
        }
        std::array::from_fn(|j| {
            std::array::from_fn(|i| {
                let (mut a0, mut a1) = ([0f32; 8], [0f32; 8]);
                _mm256_storeu_ps(a0.as_mut_ptr(), t0[j][i]);
                _mm256_storeu_ps(a1.as_mut_ptr(), t1[j][i]);
                tl.sum(
                    hadd_seq_fma(&a0, &a1),
                    std::slice::from_raw_parts(w.add(i * kp), k),
                    std::slice::from_raw_parts(x.add(j * kp), k),
                    q,
                    k,
                    true,
                )
            })
        })
    }

    #[target_feature(enable = "avx,fma")]
    pub(super) unsafe fn gemm_fma(a: &PackedF32, x: &[f32], n: usize, out: &mut [f32]) {
        // 4 rows x 2 columns x 2 accumulator sets = 16 ymm (the weights are re-loaded from L1 per column)
        tiles!(a, x, n, out, fma_tile, 2, x86_tail())
    }

    #[inline(always)]
    unsafe fn avx512_tile<const R: usize, const C: usize>(
        w: *const f32,
        kp: usize,
        x: *const f32,
        k: usize,
        tl: X86Tail,
    ) -> [[f32; R]; C] {
        let q = k / 16 * 16;
        let mut t = [[_mm512_setzero_ps(); R]; C];
        let mut c = 0;
        while c < q {
            let wv: [__m512; R] = std::array::from_fn(|i| _mm512_loadu_ps(w.add(i * kp + c)));
            for j in 0..C {
                let xv = _mm512_loadu_ps(x.add(j * kp + c));
                for i in 0..R {
                    t[j][i] = _mm512_fmadd_ps(wv[i], xv, t[j][i]);
                }
            }
            c += 16;
        }
        std::array::from_fn(|j| {
            std::array::from_fn(|i| {
                let mut a = [0f32; 16];
                _mm512_storeu_ps(a.as_mut_ptr(), t[j][i]);
                tl.sum(
                    reduce16(&a),
                    std::slice::from_raw_parts(w.add(i * kp), k),
                    std::slice::from_raw_parts(x.add(j * kp), k),
                    q,
                    k,
                    false,
                )
            })
        })
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn gemm_avx512(a: &PackedF32, x: &[f32], n: usize, out: &mut [f32]) {
        // 4 rows x 4 columns: 16 accumulators + 4 weight + 1 x register (32 zmm)
        tiles!(a, x, n, out, avx512_tile, 4, x86_tail())
    }
}
