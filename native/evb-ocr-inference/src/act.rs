// Modified by EVB Viewer: select the portable pair-table kernel without host probes.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/lstm/functions.h, src/ccutil/helpers.h
//   (C) Copyright 2014, Google Inc.
//   (c) Copyright 2009, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Tesseract's table+linear interpolation based tanh/logistic (functions.h), bit-exact.
//!
//! It also defines the **FMA contraction (fp-contract) policy**: C++ compilers can contract expressions
//! of the form `a + b * c` into a single-rounding `fmadd`. Which expression gets contracted depends on
//! the compiler (clang `-ffp-contract=on`: only within a single expression; GCC
//! `-ffp-contract=fast`: across expressions too, plus vectorization differences) and on the target (no
//! FMA on the base x86_64 target). Every such place in Tesseract's inference path is named a [`Site`];
//! the [`fused`] table says whether Tesseract contracts that place on this build target. Vector versions
//! are bit-identical to the scalar version of their own architecture.
use crate::tables::{LOGISTIC, TANH};

const TABLE_SIZE: usize = 4096;
const SCALE: f32 = 256.0;

/// The (default) C++ compiler that builds Tesseract on this target. The platform assumption is the
/// same as [`crate::cxxsort::STL`]: Apple/Android/FreeBSD -> clang, MSVC target -> MSVC,
/// the rest (Linux distributions, MinGW) -> GCC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cxx {
    Clang,
    Gcc,
    Msvc,
}

pub const CXX: Cxx = if cfg!(any(
    target_vendor = "apple",
    target_os = "android",
    target_os = "freebsd"
)) {
    Cxx::Clang
} else if cfg!(target_env = "msvc") {
    Cxx::Msvc
} else {
    Cxx::Gcc
};

/// Float expressions in Tesseract's inference path that the compiler can contract into FMA.
/// Every place was verified by disassembly (macOS: Apple clang 17 / Xcode 26; Linux arm64: Ubuntu 24.04
/// GCC 13.3, default cmake Release; docker/Dockerfile environment). When a new place is added it is recorded in [`fused`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Site {
    /// functions.h:56/71 `Tanh`/`Logistic`: `i0 + (i1 - i0) * (x - index)`
    ActInterp,
    /// functions.h:231 `MultiplyAccumulate` (lstm.cpp cell state): `out[i] += u[i] * v[i]`
    LstmCellAcc,
    /// ltrresultiterator.cpp:139 `Confidence`: `100 + 5 * certainty`
    WordConfidence,
    /// hocrrenderer.cpp (lstm_choice_mode=2): `100 - lstm_rating_coefficient * rating` (double)
    ChoiceConfidence,
    /// dotproductneon.cpp:47 tail loop `total += *u++ * *v++`: the first 4-lane group of the
    /// remaining (k % 8) elements. clang vectorizes this group with ordered sums (fmul + fadd, no FMA); GCC
    /// does not vectorize it and does an fmadd per element.
    NeonDotTail4,
    /// dotproductneon.cpp:47 tail loop, the (< 4) elements remaining after the 4-lane group
    NeonDotTail,
    /// simddetect.cpp:130 `DotProductGeneric`: `total += u[k] * v[k]` (only `dotproduct=generic`)
    DotGeneric,
    /// dotproductfma.cpp / dotproductavx512.cpp tail `result += *u++ * *v++` (these files are compiled
    /// with `-mfma` / `-mavx512f`, which also enables FMA). This entry is only the *default* of the
    /// scalar remainder; the exact shape of the tail depends on the compiler AND the optimization
    /// level and is selected at runtime by [`crate::gemm::x86_tail`] (disassembly, GCC 11–15 / clang 18–21):
    /// clang: every element fused; GCC `-O3` (cmake Release): an unfused 8-wide (`vmulps`) block,
    /// for DotProductFMA also an unfused 4-wide block, the rest fused; GCC `-O2` (autotools /
    /// distribution packages, e.g. Ubuntu `libtesseract5`): vectorized but never contracted -> all unfused.
    X86DotTail,
    /// linlsq.cpp:53-64 `LLSQ::add(x, y[, w])`: `sigx += x * w`, `sigy += y * w`, `sigxx += x * x [* w]`.
    /// clang contracts each one into an fmadd; GCC 13 (-O3, aarch64) computes the products scalar and puts
    /// the sums into 2-wide vectors (SLP) -> no contraction; GCC 15 `-march=x86-64-v3` adds these in one
    /// 4-wide `vaddpd` (with `total_weight`) -> no contraction either.
    LlsqAdd,
    /// linlsq.cpp:56-57/64-65 `LLSQ::add`: `sigxy += x * y [* w]`, `sigyy += y * y [* w]`. As [`Site::LlsqAdd`],
    /// except GCC 15 `-march=x86-64-v3`, which updates this pair with one 2-wide `vfmadd213pd` (contracted).
    LlsqAddPair,
    /// linlsq.cpp:89-91 `LLSQ::remove`: `sigxx -= x * x` etc. GCC contracts into fmsub; clang
    /// (with the same SLP vectorization) does not contract.
    LlsqRemove,
    /// General rule: `a * b + c` within a single expression (see [`ContractFma`]); the places where page layout,
    /// OSD, libtiff colour conversion etc. behave the same under clang and GCC.
    Contract,
}

/// The x86-64 ISA level the reference Tesseract was compiled for (GCC/clang `-march`). It decides whether
/// the compiler may contract `a + b * c` into FMA at all: the base x86-64 ISA (and x86-64-v2) has no FMA,
/// x86-64-v3 (AVX2 + FMA) and above do, and GCC contracts by default (`-ffp-contract=fast`).
///
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum X86Level {
    /// `-march=x86-64` / `x86-64-v2`: no FMA instructions, nothing is contracted.
    Baseline,
    /// `-march=x86-64-v3` with GCC: FMA available, GCC contracts (table in [`fused_in`]). Verified against
    /// Tesseract 5.5.4 built with Ubuntu 26.04's amd64v3 `gcc-15` (15.2.0). `x86-64-v4` is accepted and
    /// treated the same (not verified: AVX-512 as the baseline may change GCC's vectorization of the tails).
    V3,
}

pub const fn x86_level() -> X86Level {
    X86Level::Baseline
}

/// Does Tesseract built on this target (with the default compiler and, on x86-64, the default ISA level)
/// contract `site` into FMA? Compile-time table; [`fused`] adds the runtime x86-64 level.
///
/// | target | ActInterp, LstmCellAcc, *Confidence, NeonDotTail, DotGeneric, Contract | NeonDotTail4 | LlsqAdd | LlsqAddPair | LlsqRemove | X86DotTail |
/// |---|---|---|---|---|---|---|
/// | aarch64 + clang (macOS) | yes | no | yes | yes | no | — |
/// | aarch64 + GCC (Linux) | yes | yes | no | no | yes | — |
/// | aarch64 + MSVC | no (not verified; VS2022 `/fp:precise` does not contract) | no | no | no | no | — |
/// | x86_64 + GCC/clang, x86-64 (v1/v2) | no (no FMA in the ISA; Tesseract `ENABLE_NATIVE` off by default) | — | no | no | no | yes¹ |
/// | x86_64 + GCC, x86-64-v3 ([`fused_in`]) | yes | — | no | yes | yes | yes¹ |
/// | x86_64 + MSVC | no | — | no | no | no | no (not verified) |
///
/// ¹ the scalar remainder only; see [`Site::X86DotTail`] and [`crate::gemm::X86Tail`].
pub const fn fused_default(site: Site) -> bool {
    if let Site::X86DotTail = site {
        return cfg!(target_arch = "x86_64") && !matches!(CXX, Cxx::Msvc);
    }
    if !cfg!(target_arch = "aarch64") {
        return false;
    }
    !matches!(
        (CXX, site),
        (Cxx::Msvc, _)
            | (Cxx::Clang, Site::NeonDotTail4 | Site::LlsqRemove)
            | (Cxx::Gcc, Site::LlsqAdd | Site::LlsqAddPair)
    )
}

/// The x86-64 GCC table for an ISA level (independent of the host, for tests and tools). x86-64-v3,
/// from the disassembly of Tesseract 5.5.4 built by Ubuntu 26.04's amd64v3 `gcc-15` (cmake Release, -O3):
/// `Tanh`/`Logistic` interpolation `vfmadd132ss`/`vfnmsub132ss`, the LSTM `MultiplyAccumulate` and
/// `LTRResultIterator::Confidence` `vfmadd`, the hOCR choice confidence `vfnmadd132sd`, `LLSQ::add` as in
/// [`Site::LlsqAdd`]/[`Site::LlsqAddPair`], `LLSQ::remove` `vfnmadd`; DotProductAVX/SSE tails see
/// [`crate::gemm::avx_sse_tail`].
pub const fn fused_in(level: X86Level, site: Site) -> bool {
    match level {
        X86Level::Baseline => matches!(site, Site::X86DotTail),
        X86Level::V3 => !matches!(site, Site::NeonDotTail4 | Site::NeonDotTail | Site::LlsqAdd),
    }
}

/// Does the reference Tesseract contract `site` into FMA? [`fused_default`], except on x86-64 with a
/// GCC/clang reference, where the ISA level is chosen at run time ([`x86_level`]).
#[inline(always)]
pub fn fused(site: Site) -> bool {
    if cfg!(target_arch = "x86_64") && !matches!(CXX, Cxx::Msvc) {
        return fused_in(x86_level(), site);
    }
    fused_default(site)
}

/// `acc + a * b`, with Tesseract's rounding at `site` (a single rounding if contracted).
#[inline(always)]
pub fn mul_add_at(site: Site, acc: f32, a: f32, b: f32) -> f32 {
    if fused(site) {
        a.mul_add(b, acc)
    } else {
        acc + a * b
    }
}

/// double version of [`mul_add_at`].
#[inline(always)]
pub fn mul_add_at_f64(site: Site, acc: f64, a: f64, b: f64) -> f64 {
    if fused(site) {
        a.mul_add(b, acc)
    } else {
        acc + a * b
    }
}

/// The rounding of `a * b + c` within a single C/C++ expression in Tesseract/Leptonica/libtiff built on this
/// target ([`Site::Contract`]): on arm64 clang and GCC contract; on x86-64 (base target without FMA)
/// and MSVC it is a separate multiply + add; on x86-64-v3 ([`X86Level::V3`]) GCC contracts. For the many individual places such as page layout, `x.fma_c(y, z)`
/// is written instead of `x.mul_add(y, z)`; places that behave differently between compilers have their own `Site`.
pub trait ContractFma: Copy {
    fn fma_c(self, b: Self, c: Self) -> Self;
}
impl ContractFma for f32 {
    #[inline(always)]
    fn fma_c(self, b: f32, c: f32) -> f32 {
        mul_add_at(Site::Contract, c, self, b)
    }
}
impl ContractFma for f64 {
    #[inline(always)]
    fn fma_c(self, b: f64, c: f64) -> f64 {
        mul_add_at_f64(Site::Contract, c, self, b)
    }
}

/// Compile-time default of the activation interpolation contraction ([`Site::ActInterp`] per
/// [`fused_default`]); the aarch64 vector kernels choose by it. On x86-64 the run-time [`fma_contract`]
/// decides ([`x86_level`]).
#[allow(dead_code)]
pub const FMA_CONTRACT: bool = fused_default(Site::ActInterp);

/// Does the reference contract `a * b + c` ([`Site::Contract`], run time: includes [`x86_level`])? For the
/// places outside the network (renderers, OSD) that follow the general rule.
#[inline(always)]
pub fn fma_contract() -> bool {
    fused(Site::Contract)
}

/// Tesseract's `acc += a * b` operation (LSTM cell state, [`Site::LstmCellAcc`]).
#[inline(always)]
pub fn mul_acc(acc: f32, a: f32, b: f32) -> f32 {
    mul_add_at(Site::LstmCellAcc, acc, a, b)
}

/// i0 + (i1 - i0) * frac, contracted (`F`) or not. Loops take the [`Site::ActInterp`] decision once
/// ([`apply_scalar`]) so that their bodies stay branch-free; on aarch64 it is a compile-time constant.
#[inline(always)]
fn interp_n<const F: bool>(i0: f32, i1: f32, frac: f32) -> f32 {
    if F {
        (i1 - i0).mul_add(frac, i0)
    } else {
        i0 + (i1 - i0) * frac
    }
}

#[inline(always)]
fn lookup<const F: bool>(tab: &[f32; TABLE_SIZE], x: f32) -> f32 {
    // x >= 0 guaranteed (or NaN: index 0, result NaN — same as C++).
    let x = x * SCALE;
    let index = x as u32; // C++: static_cast<unsigned>(x)  (aarch64: fcvtzu, NaN -> 0)
    if index >= (TABLE_SIZE as u32 - 1) {
        return 1.0;
    }
    let i0 = tab[index as usize];
    let i1 = tab[index as usize + 1];
    interp_n::<F>(i0, i1, x - index as f32)
}

#[inline(always)]
fn tanh_n<const F: bool>(x: f32) -> f32 {
    let t = &TANH;
    if x < 0.0 {
        -lookup::<F>(t, -x)
    } else {
        lookup::<F>(t, x)
    }
}

#[inline(always)]
fn logistic_n<const F: bool>(x: f32) -> f32 {
    let t = &LOGISTIC;
    if x < 0.0 {
        1.0 - lookup::<F>(t, -x)
    } else {
        lookup::<F>(t, x)
    }
}

/// Tesseract's `Tanh` (table + interpolation, rounding per [`Site::ActInterp`]).
#[inline(always)]
pub fn tanh(x: f32) -> f32 {
    if fused(Site::ActInterp) {
        tanh_n::<true>(x)
    } else {
        tanh_n::<false>(x)
    }
}

/// Tesseract's `Logistic` (table + interpolation, rounding per [`Site::ActInterp`]).
#[inline(always)]
pub fn logistic(x: f32) -> f32 {
    if fused(Site::ActInterp) {
        logistic_n::<true>(x)
    } else {
        logistic_n::<false>(x)
    }
}

pub fn tanh_slice(v: &mut [f32]) {
    apply(v, false)
}
pub fn logistic_slice(v: &mut [f32]) {
    apply(v, true)
}

#[inline(always)]
fn apply_scalar_n<const F: bool>(v: &mut [f32], logistic_fn: bool) {
    for x in v.iter_mut() {
        *x = if logistic_fn {
            logistic_n::<F>(*x)
        } else {
            tanh_n::<F>(*x)
        };
    }
}

#[inline(always)]
#[allow(dead_code)]
fn apply_scalar(v: &mut [f32], logistic_fn: bool) {
    if fused(Site::ActInterp) {
        apply_scalar_n::<true>(v, logistic_fn)
    } else {
        apply_scalar_n::<false>(v, logistic_fn)
    }
}

/// Vector implementation of the tanh/logistic table lookup. All variants are bit-identical to the
/// scalar [`tanh`]/[`logistic`] (same f32 operations in the same order); they differ only in how the
/// two table entries per element are fetched.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum ActImpl {
    /// scalar loop
    Scalar,
    /// x86 AVX2: two 8-lane `vgatherdps` (i0, i1)
    Gather,
    /// x86 AVX-512F: two 16-lane `vgatherdps` (only selectable on `Isa::Vnni512`)
    Gather512,
    /// x86 AVX2: indices computed in a vector, (i0, i1) loaded with scalar loads, interpolation in a vector
    Hybrid,
    /// (i0, i1 - i0) pair table, one 8-byte load per element (`movsd`/`movhps`) + `shufps` de-interleave
    /// (x86 AVX2) / `ld1` + `uzp` (aarch64 NEON)
    Pair,
    /// x86 AVX2: pair table fetched with two 4-lane `vpgatherdq` (one gathered element per table pair)
    GatherPair,
}

impl ActImpl {
    /// Can it run on this CPU (with the active [`crate::gemm::isa`])?
    #[allow(dead_code)]
    pub fn available(self) -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            use crate::gemm::{Isa, isa};
            match self {
                ActImpl::Scalar => true,
                ActImpl::Gather512 => isa() == Isa::Vnni512,
                _ => isa() != Isa::Scalar, // isa() != Scalar => AVX2 present
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            matches!(self, ActImpl::Scalar)
                || (self == ActImpl::Pair && crate::gemm::isa() != crate::gemm::Isa::Scalar)
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            self == ActImpl::Scalar
        }
    }

    #[allow(dead_code)]
    pub fn detect() -> ActImpl {
        if ActImpl::Pair.available() {
            ActImpl::Pair
        } else {
            ActImpl::Scalar
        }
    }
}

#[allow(dead_code)]
pub fn act_impl() -> ActImpl {
    static M: std::sync::OnceLock<ActImpl> = std::sync::OnceLock::new();
    *M.get_or_init(ActImpl::detect)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn apply(v: &mut [f32], logistic: bool) {
    apply_with(act_impl(), v, logistic)
}

/// tanh (`logistic == false`) or logistic in place with a specific implementation (benchmarks/tests);
/// an implementation unavailable on this CPU falls back to scalar. Bit-identical for every `imp`.
#[allow(dead_code)]
pub fn apply_with(imp: ActImpl, v: &mut [f32], logistic: bool) {
    let imp = if imp.available() {
        imp
    } else {
        ActImpl::Scalar
    };
    #[cfg(target_arch = "x86_64")]
    {
        let tab = if logistic { &LOGISTIC } else { &TANH };
        let tp = if logistic { &LOGISTIC_P } else { &TANH_P };
        // A contracted interpolation (x86-64-v3 reference) needs FMA on this CPU; without it the scalar
        // path (`f32::mul_add`, correctly rounded in software) gives the same bits.
        let fma = fused(Site::ActInterp);
        // SAFETY: available() checked the CPU features (AVX2 / AVX-512F), FMA is checked here.
        unsafe {
            match (imp, fma) {
                (ActImpl::Scalar, _) => {}
                (_, true) if !std::arch::is_x86_feature_detected!("fma") => {}
                (ActImpl::Gather, false) => return act_gather(tab, v, logistic),
                (ActImpl::Gather, true) => return act_gather_fma(tab, v, logistic),
                (ActImpl::Gather512, false) => return act_gather512(tab, v, logistic),
                (ActImpl::Gather512, true) => return act_gather512_fma(tab, v, logistic),
                (ActImpl::Hybrid, false) => return act_hybrid(tab, v, logistic),
                (ActImpl::Hybrid, true) => return act_hybrid_fma(tab, v, logistic),
                (ActImpl::Pair, false) => return act_pair(tp, v, logistic),
                (ActImpl::Pair, true) => return act_pair_fma(tp, v, logistic),
                (ActImpl::GatherPair, false) => return act_gpair(tp, v, logistic),
                (ActImpl::GatherPair, true) => return act_gpair_fma(tp, v, logistic),
            }
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if imp == ActImpl::Pair {
            // SAFETY: a base feature on aarch64 NEON.
            unsafe { apply_neon(v, logistic) };
            return;
        }
    }
    let _ = imp;
    apply_scalar(v, logistic)
}

// ---------------------------------------------------------------------------------------------
// (i0, i1 - i0) pair tables (aarch64 NEON, x86 AVX2)

/// (i0, i1 - i0) pairs: the interpolation difference is precomputed at compile time (same f32 subtraction -> same bits).
#[cfg(any(
    target_arch = "aarch64",
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
const fn pairs(t: &[f32; TABLE_SIZE]) -> [[f32; 2]; TABLE_SIZE] {
    let mut o = [[0.0f32; 2]; TABLE_SIZE];
    let mut i = 0;
    while i < TABLE_SIZE {
        o[i][0] = t[i];
        o[i][1] = if i + 1 < TABLE_SIZE {
            t[i + 1] - t[i]
        } else {
            0.0
        };
        i += 1;
    }
    o
}
#[cfg(any(
    target_arch = "aarch64",
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
pub(crate) static TANH_P: [[f32; 2]; TABLE_SIZE] = pairs(&TANH);
#[cfg(any(
    target_arch = "aarch64",
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
pub(crate) static LOGISTIC_P: [[f32; 2]; TABLE_SIZE] = pairs(&LOGISTIC);

// ---------------------------------------------------------------------------------------------
// aarch64 NEON

/// 4-lane table lookup: the same instruction sequence as scalar `tanh`/`logistic` (fcvtzu, ucvtf, fsub, fmadd).
/// The table holds (i0, i1 - i0) pairs: a single 8-byte load per lane, the difference ready (the same f32
/// subtraction as the scalar `i1 - i0`, at compile time). Indices are moved to GPRs as 2 x u64 and split
/// (faster than 4 umov); sidx <= 4094.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) unsafe fn lookup4p(
    tab: &[[f32; 2]; TABLE_SIZE],
    x: std::arch::aarch64::float32x4_t,
    logistic: bool,
) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;
    unsafe {
        let neg = vcltq_f32(x, vdupq_n_f32(0.0)); // NaN -> false (the scalar `x < 0.0`)
        let ax = vabsq_f32(x);
        let xs = vmulq_f32(ax, vdupq_n_f32(SCALE));
        let idx = vcvtq_u32_f32(xs);
        let big = vcgeq_u32(idx, vdupq_n_u32(TABLE_SIZE as u32 - 1));
        let sidx = vbicq_u32(idx, big);
        let tp = tab.as_ptr() as *const f64;
        let lo = vgetq_lane_u64::<0>(vreinterpretq_u64_u32(sidx));
        let hi = vgetq_lane_u64::<1>(vreinterpretq_u64_u32(sidx));
        let p0 = vld1_u64(tp.add((lo as u32) as usize) as *const u64);
        let p1 = vld1_u64(tp.add((lo >> 32) as usize) as *const u64);
        let p2 = vld1_u64(tp.add((hi as u32) as usize) as *const u64);
        let p3 = vld1_u64(tp.add((hi >> 32) as usize) as *const u64);
        let (a, b) = (
            vreinterpretq_f32_u64(vcombine_u64(p0, p1)),
            vreinterpretq_f32_u64(vcombine_u64(p2, p3)),
        );
        let i0 = vuzp1q_f32(a, b);
        let d = vuzp2q_f32(a, b);
        let frac = vsubq_f32(xs, vcvtq_f32_u32(idx));
        let r = if FMA_CONTRACT {
            vfmaq_f32(i0, d, frac)
        } else {
            vaddq_f32(i0, vmulq_f32(d, frac))
        };
        let r = vbslq_f32(big, vdupq_n_f32(1.0), r);
        let fl = if logistic {
            vsubq_f32(vdupq_n_f32(1.0), r)
        } else {
            vnegq_f32(r)
        };
        vbslq_f32(neg, fl, r)
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn apply_neon(v: &mut [f32], logistic: bool) {
    use std::arch::aarch64::*;
    let tab = if logistic { &LOGISTIC_P } else { &TANH_P };
    let n = v.len();
    let p = v.as_mut_ptr();
    let mut i = 0;
    unsafe {
        while i + 8 <= n {
            let a = lookup4p(tab, vld1q_f32(p.add(i)), logistic);
            let b = lookup4p(tab, vld1q_f32(p.add(i + 4)), logistic);
            vst1q_f32(p.add(i), a);
            vst1q_f32(p.add(i + 4), b);
            i += 8;
        }
        if i + 4 <= n {
            vst1q_f32(p.add(i), lookup4p(tab, vld1q_f32(p.add(i)), logistic));
            i += 4;
        }
    }
    apply_scalar(&mut v[i..], logistic);
}

/// 4-lane version of [`quantize`] (i32, clamped to [-127, 127]).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn quant4(x: std::arch::aarch64::float32x4_t) -> std::arch::aarch64::int32x4_t {
    use std::arch::aarch64::*;
    unsafe {
        let t = vmulq_f32(x, vdupq_n_f32(127.0));
        // round_f32: t>=0 ? (t+0.5) as i32 : -((-t+0.5) as i32); fcvtzs = Rust `as` (saturating, NaN->0)
        let m = vcvtq_s32_f32(vaddq_f32(vabsq_f32(t), vdupq_n_f32(0.5)));
        let neg = vcltq_f32(t, vdupq_n_f32(0.0));
        let r = vbslq_s32(neg, vnegq_s32(m), m);
        vmaxq_s32(vminq_s32(r, vdupq_n_s32(127)), vdupq_n_s32(-127))
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn quantize_neon(src: &[f32], dst: &mut [i8]) {
    use std::arch::aarch64::*;
    let n = src.len();
    let (s, d) = (src.as_ptr(), dst.as_mut_ptr());
    let mut i = 0;
    unsafe {
        let q4 = |x: float32x4_t| -> int32x4_t { quant4(x) };
        while i + 8 <= n {
            let a = q4(vld1q_f32(s.add(i)));
            let b = q4(vld1q_f32(s.add(i + 4)));
            let h = vcombine_s16(vmovn_s32(a), vmovn_s32(b));
            vst1_s8(d.add(i), vmovn_s16(h));
            i += 8;
        }
    }
    for k in i..n {
        dst[k] = quantize(src[k]);
    }
}

// ---------------------------------------------------------------------------------------------
// x86_64 AVX2 / AVX-512

/// `i0 + d * frac` in the reference's rounding: `F` = contracted (x86-64-v3 build, [`Site::ActInterp`]).
/// The helpers below are `inline(always)` without `target_feature`: each `act_*` entry point exists as an
/// AVX2 (unfused) and an AVX2+FMA (fused) instance and the helpers are compiled into both.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn interp8<const F: bool>(
    i0: std::arch::x86_64::__m256,
    d: std::arch::x86_64::__m256,
    frac: std::arch::x86_64::__m256,
) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    if F {
        _mm256_fmadd_ps(d, frac, i0)
    } else {
        _mm256_add_ps(i0, _mm256_mul_ps(d, frac))
    }
}

/// Vector tanh/logistic (AVX2 gather). Bit-identical to the scalar version: same f32 operations (FMA only
/// where the reference contracts, `F`).
/// NaN input is forced to index 0 (scalar `NaN as u32 == 0`), the result is NaN — no out-of-range gather.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn lookup8<const F: bool>(
    tab: &[f32; TABLE_SIZE],
    x: std::arch::x86_64::__m256,
    logistic: bool,
) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    let sign = _mm256_set1_ps(-0.0);
    let neg = _mm256_cmp_ps(x, _mm256_setzero_ps(), _CMP_LT_OQ);
    let ax = _mm256_andnot_ps(sign, x); // |x|  (same as -x when x<0)
    let xs = _mm256_mul_ps(ax, _mm256_set1_ps(SCALE));
    // index = (unsigned)xs ; if xs >= 4095 the result is 1. In the xs < 4095 region cvtt == unsigned cast.
    let lim = _mm256_set1_ps((TABLE_SIZE - 1) as f32);
    let big = _mm256_cmp_ps(xs, lim, _CMP_GE_OQ);
    let ok = _mm256_cmp_ps(xs, lim, _CMP_LT_OQ); // false for large and NaN lanes -> index 0
    let idx = _mm256_cvttps_epi32(_mm256_and_ps(ok, xs));
    let tp = tab.as_ptr();
    let i0 = unsafe { _mm256_i32gather_ps::<4>(tp, idx) };
    let i1 = unsafe { _mm256_i32gather_ps::<4>(tp.add(1), idx) };
    let frac = _mm256_sub_ps(xs, _mm256_cvtepi32_ps(idx));
    let mut r = interp8::<F>(i0, _mm256_sub_ps(i1, i0), frac);
    r = _mm256_blendv_ps(r, _mm256_set1_ps(1.0), big);
    let flipped = if logistic {
        _mm256_sub_ps(_mm256_set1_ps(1.0), r)
    } else {
        _mm256_xor_ps(r, sign)
    };
    _mm256_blendv_ps(r, flipped, neg)
}

/// AVX-512 16-lane gather version (same operation order -> bit-exact; NaN safe).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn lookup16<const F: bool>(
    tab: &[f32; TABLE_SIZE],
    x: std::arch::x86_64::__m512,
    logistic: bool,
) -> std::arch::x86_64::__m512 {
    use std::arch::x86_64::*;
    let neg = _mm512_cmp_ps_mask::<_CMP_LT_OQ>(x, _mm512_setzero_ps());
    let ax = _mm512_abs_ps(x);
    let xs = _mm512_mul_ps(ax, _mm512_set1_ps(SCALE));
    let lim = _mm512_set1_ps((TABLE_SIZE - 1) as f32);
    let big = _mm512_cmp_ps_mask::<_CMP_GE_OQ>(xs, lim);
    let ok = _mm512_cmp_ps_mask::<_CMP_LT_OQ>(xs, lim);
    let idx = _mm512_cvttps_epi32(_mm512_maskz_mov_ps(ok, xs));
    let tp = tab.as_ptr();
    let i0 = unsafe { _mm512_i32gather_ps::<4>(idx, tp) };
    let i1 = unsafe { _mm512_i32gather_ps::<4>(idx, tp.add(1)) };
    let frac = _mm512_sub_ps(xs, _mm512_cvtepi32_ps(idx));
    let d = _mm512_sub_ps(i1, i0);
    let r = if F {
        _mm512_fmadd_ps(d, frac, i0)
    } else {
        _mm512_add_ps(i0, _mm512_mul_ps(d, frac))
    };
    let r = _mm512_mask_mov_ps(r, big, _mm512_set1_ps(1.0));
    // sign flip via integer xor (_mm512_xor_ps requires AVX512DQ; only AVX512F is available here)
    let flipped = if logistic {
        _mm512_sub_ps(_mm512_set1_ps(1.0), r)
    } else {
        _mm512_castsi512_ps(_mm512_xor_si512(
            _mm512_castps_si512(r),
            _mm512_set1_epi32(i32::MIN),
        ))
    };
    _mm512_mask_mov_ps(r, neg, flipped)
}

/// Instead of gather: indices/fraction in a vector, table reads scalar (2 loads/element in L1), interpolation in the vector.
/// Same operation order as lookup8 -> bit-exact.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn apply_hybrid<const F: bool>(tab: &[f32; TABLE_SIZE], v: &mut [f32], logistic: bool) {
    use std::arch::x86_64::*;
    let sign = _mm256_set1_ps(-0.0);
    let one = _mm256_set1_ps(1.0);
    let lim = _mm256_set1_ps((TABLE_SIZE - 1) as f32);
    let sc = _mm256_set1_ps(SCALE);
    let mut i = 0;
    let mut idx = [0i32; 8];
    let mut a0 = [0f32; 8];
    let mut a1 = [0f32; 8];
    while i + 8 <= v.len() {
        unsafe {
            let p = v.as_mut_ptr().add(i);
            let x = _mm256_loadu_ps(p);
            let neg = _mm256_cmp_ps(x, _mm256_setzero_ps(), _CMP_LT_OQ);
            let xs = _mm256_mul_ps(_mm256_andnot_ps(sign, x), sc);
            let big = _mm256_cmp_ps(xs, lim, _CMP_GE_OQ);
            let ok = _mm256_cmp_ps(xs, lim, _CMP_LT_OQ); // NaN/large -> index 0
            let vi = _mm256_cvttps_epi32(_mm256_and_ps(ok, xs));
            _mm256_storeu_si256(idx.as_mut_ptr() as *mut __m256i, vi);
            for k in 0..8 {
                let j = *idx.get_unchecked(k) as usize; // 0 <= j <= 4094
                *a0.get_unchecked_mut(k) = *tab.get_unchecked(j);
                *a1.get_unchecked_mut(k) = *tab.get_unchecked(j + 1);
            }
            let i0 = _mm256_loadu_ps(a0.as_ptr());
            let i1 = _mm256_loadu_ps(a1.as_ptr());
            let frac = _mm256_sub_ps(xs, _mm256_cvtepi32_ps(vi));
            let mut r = interp8::<F>(i0, _mm256_sub_ps(i1, i0), frac);
            r = _mm256_blendv_ps(r, one, big);
            let fl = if logistic {
                _mm256_sub_ps(one, r)
            } else {
                _mm256_xor_ps(r, sign)
            };
            _mm256_storeu_ps(p, _mm256_blendv_ps(r, fl, neg));
        }
        i += 8;
    }
    apply_scalar_n::<F>(&mut v[i..], logistic);
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn apply256<const F: bool>(tab: &[f32; TABLE_SIZE], v: &mut [f32], logistic: bool) {
    use std::arch::x86_64::*;
    let mut i = 0;
    while i + 8 <= v.len() {
        unsafe {
            let p = v.as_mut_ptr().add(i);
            _mm256_storeu_ps(p, lookup8::<F>(tab, _mm256_loadu_ps(p), logistic));
        }
        i += 8;
    }
    apply_scalar_n::<F>(&mut v[i..], logistic);
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn apply512<const F: bool>(tab: &[f32; TABLE_SIZE], v: &mut [f32], logistic: bool) {
    use std::arch::x86_64::*;
    let mut i = 0;
    while i + 16 <= v.len() {
        unsafe {
            let p = v.as_mut_ptr().add(i);
            _mm512_storeu_ps(p, lookup16::<F>(tab, _mm512_loadu_ps(p), logistic));
        }
        i += 16;
    }
    unsafe { apply256::<F>(tab, &mut v[i..], logistic) };
}

/// Shared front half of the AVX2 lookups: (|x|*256, index (0 for big/NaN lanes), big mask, neg mask).
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn prep8(
    x: std::arch::x86_64::__m256,
) -> (
    std::arch::x86_64::__m256,
    std::arch::x86_64::__m256i,
    std::arch::x86_64::__m256,
    std::arch::x86_64::__m256,
) {
    use std::arch::x86_64::*;
    let sign = _mm256_set1_ps(-0.0);
    let lim = _mm256_set1_ps((TABLE_SIZE - 1) as f32);
    let neg = _mm256_cmp_ps(x, _mm256_setzero_ps(), _CMP_LT_OQ);
    let xs = _mm256_mul_ps(_mm256_andnot_ps(sign, x), _mm256_set1_ps(SCALE));
    let big = _mm256_cmp_ps(xs, lim, _CMP_GE_OQ);
    let ok = _mm256_cmp_ps(xs, lim, _CMP_LT_OQ); // NaN/large -> index 0
    let vi = _mm256_cvttps_epi32(_mm256_and_ps(ok, xs));
    (xs, vi, big, neg)
}

/// Back half: r = i0 + d * frac ([`interp8`]), big -> 1, sign handling.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn finish8<const F: bool>(
    i0: std::arch::x86_64::__m256,
    d: std::arch::x86_64::__m256,
    xs: std::arch::x86_64::__m256,
    vi: std::arch::x86_64::__m256i,
    big: std::arch::x86_64::__m256,
    neg: std::arch::x86_64::__m256,
    logistic: bool,
) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    let one = _mm256_set1_ps(1.0);
    let frac = _mm256_sub_ps(xs, _mm256_cvtepi32_ps(vi));
    let r = interp8::<F>(i0, d, frac);
    let r = _mm256_blendv_ps(r, one, big);
    let fl = if logistic {
        _mm256_sub_ps(one, r)
    } else {
        _mm256_xor_ps(r, _mm256_set1_ps(-0.0))
    };
    _mm256_blendv_ps(r, fl, neg)
}

/// Pair-table lookup (x86 port of the NEON [`lookup4p`] technique): one 8-byte load per element
/// (`movsd` + `movhps`, two pairs per xmm), de-interleaved with `shufps` into i0 and d = i1 - i0.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn apply_pair<const F: bool>(tab: &[[f32; 2]; TABLE_SIZE], v: &mut [f32], logistic: bool) {
    use std::arch::x86_64::*;
    let tp = tab.as_ptr() as *const f64;
    let n = v.len();
    let p = v.as_mut_ptr();
    let mut i = 0;
    while i + 8 <= n {
        unsafe {
            let (xs, vi, big, neg) = prep8(_mm256_loadu_ps(p.add(i)));
            // 0 <= index <= 4094; extracting via two 64-bit lanes per half is cheaper than a store + 8 loads
            let lo = _mm256_castsi256_si128(vi);
            let hi = _mm256_extracti128_si256::<1>(vi);
            let (l0, l1) = (
                _mm_cvtsi128_si64(lo) as u64,
                _mm_extract_epi64::<1>(lo) as u64,
            );
            let (h0, h1) = (
                _mm_cvtsi128_si64(hi) as u64,
                _mm_extract_epi64::<1>(hi) as u64,
            );
            let ld = |a: u64, b: u64| -> __m128 {
                let q = _mm_load_sd(tp.add((a & 0xffff_ffff) as usize));
                _mm_castpd_ps(_mm_loadh_pd(q, tp.add((b) as usize)))
            };
            let q0 = ld(l0, l0 >> 32); // pairs of elements 0, 1
            let q1 = ld(l1, l1 >> 32); // 2, 3
            let q2 = ld(h0, h0 >> 32); // 4, 5
            let q3 = ld(h1, h1 >> 32); // 6, 7
            let a = _mm256_set_m128(q2, q0);
            let b = _mm256_set_m128(q3, q1);
            let i0 = _mm256_shuffle_ps::<0x88>(a, b);
            let d = _mm256_shuffle_ps::<0xdd>(a, b);
            _mm256_storeu_ps(p.add(i), finish8::<F>(i0, d, xs, vi, big, neg, logistic));
        }
        i += 8;
    }
    apply_scalar_n::<F>(&mut v[i..], logistic);
}

/// Pair-table lookup with two 4-lane 64-bit gathers (`vpgatherdq`): 8 gathered elements per 8 lanes
/// instead of 16 for [`apply256`].
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn apply_gpair<const F: bool>(tab: &[[f32; 2]; TABLE_SIZE], v: &mut [f32], logistic: bool) {
    use std::arch::x86_64::*;
    let tp = tab.as_ptr() as *const i64;
    let n = v.len();
    let p = v.as_mut_ptr();
    let mut i = 0;
    while i + 8 <= n {
        unsafe {
            let (xs, vi, big, neg) = prep8(_mm256_loadu_ps(p.add(i)));
            let g0 =
                _mm256_castsi256_ps(_mm256_i32gather_epi64::<8>(tp, _mm256_castsi256_si128(vi))); // a b c d
            let g1 = _mm256_castsi256_ps(_mm256_i32gather_epi64::<8>(
                tp,
                _mm256_extracti128_si256::<1>(vi),
            )); // e f g h
            // shufps per 128-bit lane: [a b e f | c d g h] -> 64-bit permute (0, 2, 1, 3)
            let i0 = _mm256_shuffle_ps::<0x88>(g0, g1);
            let d = _mm256_shuffle_ps::<0xdd>(g0, g1);
            let i0 = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xd8>(_mm256_castps_pd(i0)));
            let d = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xd8>(_mm256_castps_pd(d)));
            _mm256_storeu_ps(p.add(i), finish8::<F>(i0, d, xs, vi, big, neg, logistic));
        }
        i += 8;
    }
    apply_scalar_n::<F>(&mut v[i..], logistic);
}

/// Entry points of the x86 activation kernels: the plain instance (AVX2 [+ AVX-512F], separate multiply +
/// add) and the `_fma` instance (+ FMA: contracted interpolation for an x86-64-v3 reference).
macro_rules! x86_act_entry {
    ($plain:ident, $fma:ident, $body:ident, $tab:ty, $feat:literal, $feat_fma:literal) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feat)]
        unsafe fn $plain(tab: $tab, v: &mut [f32], logistic: bool) {
            unsafe { $body::<false>(tab, v, logistic) }
        }
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feat_fma)]
        unsafe fn $fma(tab: $tab, v: &mut [f32], logistic: bool) {
            unsafe { $body::<true>(tab, v, logistic) }
        }
    };
}
x86_act_entry!(
    act_gather,
    act_gather_fma,
    apply256,
    &[f32; TABLE_SIZE],
    "avx2",
    "avx2,fma"
);
x86_act_entry!(
    act_gather512,
    act_gather512_fma,
    apply512,
    &[f32; TABLE_SIZE],
    "avx512f,avx2",
    "avx512f,avx2,fma"
);
x86_act_entry!(
    act_hybrid,
    act_hybrid_fma,
    apply_hybrid,
    &[f32; TABLE_SIZE],
    "avx2",
    "avx2,fma"
);
x86_act_entry!(
    act_pair,
    act_pair_fma,
    apply_pair,
    &[[f32; 2]; TABLE_SIZE],
    "avx2",
    "avx2,fma"
);
x86_act_entry!(
    act_gpair,
    act_gpair_fma,
    apply_gpair,
    &[[f32; 2]; TABLE_SIZE],
    "avx2",
    "avx2,fma"
);

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn quantize_avx2(src: &[f32], dst: &mut [i8]) {
    use std::arch::x86_64::*;
    let mut i = 0;
    let k127 = _mm256_set1_ps(127.0);
    let half = _mm256_set1_ps(0.5);
    let sign = _mm256_set1_ps(-0.0);
    let big = _mm256_set1_ps(1.0e9);
    let lo = _mm256_set1_epi32(-127);
    let hi = _mm256_set1_epi32(127);
    while i + 8 <= src.len() {
        unsafe {
            let a = _mm256_mul_ps(_mm256_loadu_ps(src.as_ptr().add(i)), k127);
            let neg = _mm256_cmp_ps(a, _mm256_setzero_ps(), _CMP_LT_OQ);
            let ab = _mm256_andnot_ps(sign, a);
            // NaN -> 0 (scalar `NaN as i32 == 0`); min(v, big) would turn a NaN into 1e9.
            let ord = _mm256_cmp_ps(a, a, _CMP_ORD_Q);
            let v = _mm256_and_ps(_mm256_min_ps(_mm256_add_ps(ab, half), big), ord);
            let t = _mm256_cvttps_epi32(v);
            let t = _mm256_blendv_epi8(
                t,
                _mm256_sub_epi32(_mm256_setzero_si256(), t),
                _mm256_castps_si256(neg),
            );
            let t = _mm256_max_epi32(_mm256_min_epi32(t, hi), lo);
            // 8 x i32 -> 8 x i8
            let p16 = _mm_packs_epi32(_mm256_castsi256_si128(t), _mm256_extracti128_si256(t, 1));
            let p8 = _mm_packs_epi16(p16, p16);
            _mm_storel_epi64(dst.as_mut_ptr().add(i) as *mut __m128i, p8);
        }
        i += 8;
    }
    for k in i..src.len() {
        dst[k] = quantize(src[k]);
    }
}

// ---------------------------------------------------------------------------------------------

/// NetworkIO int write: q = clamp(IntCastRounded(x*127f), ±127), vectorized.
pub fn quantize_slice(src: &[f32], dst: &mut [i8]) {
    assert_eq!(src.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if crate::gemm::isa() != crate::gemm::Isa::Scalar {
        // isa() != Scalar => avx2 available
        unsafe { quantize_avx2(src, dst) };
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if crate::gemm::isa() != crate::gemm::Isa::Scalar {
        unsafe { quantize_neon(src, dst) };
        return;
    }
    for k in 0..src.len() {
        dst[k] = quantize(src[k]);
    }
}

/// helpers.h IntCastRounded(float)
#[inline(always)]
pub fn round_f32(x: f32) -> i32 {
    if x >= 0.0 {
        (x + 0.5) as i32
    } else {
        -((-x + 0.5) as i32)
    }
}
/// helpers.h IntCastRounded(double)
#[inline(always)]
pub fn round_f64(x: f64) -> i32 {
    if x >= 0.0 {
        (x + 0.5) as i32
    } else {
        -((-x + 0.5) as i32)
    }
}

/// NetworkIO::WriteTimeStepPart int mode: float -> int8
#[inline(always)]
pub fn quantize(x: f32) -> i8 {
    round_f32(x * 127.0).clamp(-127, 127) as i8
}

/// functions.h `SoftmaxInPlace<float>`
pub fn softmax_inplace(v: &mut [f32]) {
    if v.is_empty() {
        return;
    }
    let mut max = v[0];
    for &x in &v[1..] {
        if x > max {
            max = x;
        }
    }
    let mut total = 0.0f32;
    for x in v.iter_mut() {
        let p = (*x - max).clamp(-86.0, 0.0).exp();
        total += p;
        *x = p;
    }
    if total > 0.0 {
        for x in v.iter_mut() {
            *x /= total;
        }
    }
}

/// helpers.h TRand (LCG)
pub struct TRand {
    seed: u64,
}
impl TRand {
    pub fn new(seed: u64) -> Self {
        Self { seed }
    }
    pub fn int_rand(&mut self) -> i32 {
        self.seed = self
            .seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.seed >> 33) as i32
    }
    pub fn signed_rand(&mut self, range: f64) -> f64 {
        range * 2.0 * self.int_rand() as f64 / i32::MAX as f64 - range
    }
}

/// Fused 1D LSTM gate activation + cell state + hidden output update (bit-identical to `step`):
/// `ci = tanh(g_ci)`, `gi = logistic(g_gi)`, `gf = logistic(g_gf)`, `go = logistic(g_go)`,
/// `st = clamp(st * gf + ci * gi, -100.0, 100.0)`, `ov = tanh(st) * go`.
pub fn fused_lstm_step(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    let n = st.len();
    debug_assert_eq!(g_ci.len(), n);
    debug_assert_eq!(g_gi.len(), n);
    debug_assert_eq!(g_gf.len(), n);
    debug_assert_eq!(g_go.len(), n);
    debug_assert_eq!(ov.len(), n);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        fused_lstm_step_wasm(g_ci, g_gi, g_gf, g_go, st, ov);
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is always available on aarch64.
        unsafe { fused_lstm_step_neon(g_ci, g_gi, g_gf, g_go, st, ov) };
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        let fma = fused(Site::ActInterp) && is_x86_feature_detected!("fma");
        // SAFETY: avx2 (and fma when `fma` is true) checked above.
        unsafe {
            if fma {
                fused_lstm_step_avx2_fma(g_ci, g_gi, g_gf, g_go, st, ov);
            } else {
                fused_lstm_step_avx2(g_ci, g_gi, g_gf, g_go, st, ov);
            }
        }
        return;
    }
    #[allow(unreachable_code)]
    fused_lstm_step_scalar(g_ci, g_gi, g_gf, g_go, st, ov);
}

#[inline]
fn fused_lstm_step_scalar(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    for i in 0..st.len() {
        let ci = tanh(g_ci[i]);
        let gi = logistic(g_gi[i]);
        let gf = logistic(g_gf[i]);
        let go = logistic(g_go[i]);
        let c = mul_acc(st[i] * gf, ci, gi).clamp(-100.0, 100.0);
        st[i] = c;
        ov[i] = tanh(c) * go;
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn fused_lstm_step_wasm(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    use core::arch::wasm32::*;
    let n = st.len();
    let tanh_tp = TANH_P.as_ptr().cast::<u64>();
    let log_tp = LOGISTIC_P.as_ptr().cast::<u64>();
    let v_lo = f32x4_splat(-100.0);
    let v_hi = f32x4_splat(100.0);
    let mut j = 0;
    while j + 4 <= n {
        unsafe {
            let ci = eval4_wasm::<false>(v128_load(g_ci.as_ptr().add(j).cast()), tanh_tp);
            let gi = eval4_wasm::<true>(v128_load(g_gi.as_ptr().add(j).cast()), log_tp);
            let gf = eval4_wasm::<true>(v128_load(g_gf.as_ptr().add(j).cast()), log_tp);
            let go = eval4_wasm::<true>(v128_load(g_go.as_ptr().add(j).cast()), log_tp);
            let s = v128_load(st.as_ptr().add(j).cast());
            let c = f32x4_add(f32x4_mul(s, gf), f32x4_mul(ci, gi));
            let c = f32x4_pmin(f32x4_pmax(c, v_lo), v_hi);
            v128_store(st.as_mut_ptr().add(j).cast(), c);
            let o = f32x4_mul(eval4_wasm::<false>(c, tanh_tp), go);
            v128_store(ov.as_mut_ptr().add(j).cast(), o);
        }
        j += 4;
    }
    fused_lstm_step_scalar(
        &g_ci[j..],
        &g_gi[j..],
        &g_gf[j..],
        &g_go[j..],
        &mut st[j..],
        &mut ov[j..],
    );
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn fused_lstm_step_neon(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    use std::arch::aarch64::*;
    let n = st.len();
    let mut i = 0;
    let lo = vdupq_n_f32(-100.0);
    let hi = vdupq_n_f32(100.0);
    unsafe {
        let p_ci = g_ci.as_ptr();
        let p_gi = g_gi.as_ptr();
        let p_gf = g_gf.as_ptr();
        let p_go = g_go.as_ptr();
        let p_st = st.as_mut_ptr();
        let p_ov = ov.as_mut_ptr();
        while i + 4 <= n {
            let ci = lookup4p(&TANH_P, vld1q_f32(p_ci.add(i)), false);
            let gi = lookup4p(&LOGISTIC_P, vld1q_f32(p_gi.add(i)), true);
            let gf = lookup4p(&LOGISTIC_P, vld1q_f32(p_gf.add(i)), true);
            let go = lookup4p(&LOGISTIC_P, vld1q_f32(p_go.add(i)), true);
            let s = vmulq_f32(vld1q_f32(p_st.add(i)), gf);
            let c = if FMA_CONTRACT {
                vfmaq_f32(s, ci, gi)
            } else {
                vaddq_f32(s, vmulq_f32(ci, gi))
            };
            let c = vminq_f32(vmaxq_f32(c, lo), hi);
            vst1q_f32(p_st.add(i), c);
            let tc = lookup4p(&TANH_P, c, false);
            vst1q_f32(p_ov.add(i), vmulq_f32(tc, go));
            i += 4;
        }
    }
    fused_lstm_step_scalar(
        &g_ci[i..],
        &g_gi[i..],
        &g_gf[i..],
        &g_go[i..],
        &mut st[i..],
        &mut ov[i..],
    );
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn lookup8p_avx2<const F: bool>(
    tab: &[[f32; 2]; TABLE_SIZE],
    x: std::arch::x86_64::__m256,
    logistic: bool,
) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    let tp = tab.as_ptr() as *const f64;
    let (xs, vi, big, neg) = prep8(x);
    let lo = _mm256_castsi256_si128(vi);
    let hi = _mm256_extracti128_si256::<1>(vi);
    let (l0, l1) = (
        _mm_cvtsi128_si64(lo) as u64,
        _mm_extract_epi64::<1>(lo) as u64,
    );
    let (h0, h1) = (
        _mm_cvtsi128_si64(hi) as u64,
        _mm_extract_epi64::<1>(hi) as u64,
    );
    let ld = |a: u64, b: u64| -> __m128 {
        let q = _mm_load_sd(tp.add((a & 0xffff_ffff) as usize));
        _mm_castpd_ps(_mm_loadh_pd(q, tp.add(b as usize)))
    };
    let q0 = ld(l0, l0 >> 32);
    let q1 = ld(l1, l1 >> 32);
    let q2 = ld(h0, h0 >> 32);
    let q3 = ld(h1, h1 >> 32);
    let a = _mm256_set_m128(q2, q0);
    let b = _mm256_set_m128(q3, q1);
    let i0 = _mm256_shuffle_ps::<0x88>(a, b);
    let d = _mm256_shuffle_ps::<0xdd>(a, b);
    finish8::<F>(i0, d, xs, vi, big, neg, logistic)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn fused_lstm_step_avx2_body<const F: bool>(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    use std::arch::x86_64::*;
    let n = st.len();
    let mut i = 0;
    let lo = _mm256_set1_ps(-100.0);
    let hi = _mm256_set1_ps(100.0);
    while i + 8 <= n {
        let ci = lookup8p_avx2::<F>(&TANH_P, _mm256_loadu_ps(g_ci.as_ptr().add(i)), false);
        let gi = lookup8p_avx2::<F>(&LOGISTIC_P, _mm256_loadu_ps(g_gi.as_ptr().add(i)), true);
        let gf = lookup8p_avx2::<F>(&LOGISTIC_P, _mm256_loadu_ps(g_gf.as_ptr().add(i)), true);
        let go = lookup8p_avx2::<F>(&LOGISTIC_P, _mm256_loadu_ps(g_go.as_ptr().add(i)), true);
        let s = _mm256_mul_ps(_mm256_loadu_ps(st.as_ptr().add(i)), gf);
        let c = if F {
            _mm256_fmadd_ps(ci, gi, s)
        } else {
            _mm256_add_ps(s, _mm256_mul_ps(ci, gi))
        };
        let c = _mm256_min_ps(_mm256_max_ps(c, lo), hi);
        _mm256_storeu_ps(st.as_mut_ptr().add(i), c);
        let tc = lookup8p_avx2::<F>(&TANH_P, c, false);
        _mm256_storeu_ps(ov.as_mut_ptr().add(i), _mm256_mul_ps(tc, go));
        i += 8;
    }
    fused_lstm_step_scalar(
        &g_ci[i..],
        &g_gi[i..],
        &g_gf[i..],
        &g_go[i..],
        &mut st[i..],
        &mut ov[i..],
    );
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn fused_lstm_step_avx2(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    unsafe { fused_lstm_step_avx2_body::<false>(g_ci, g_gi, g_gf, g_go, st, ov) };
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn fused_lstm_step_avx2_fma(
    g_ci: &[f32],
    g_gi: &[f32],
    g_gf: &[f32],
    g_go: &[f32],
    st: &mut [f32],
    ov: &mut [f32],
) {
    unsafe { fused_lstm_step_avx2_body::<true>(g_ci, g_gi, g_gf, g_go, st, ov) };
}

/// Evaluate four activations at a time using precomputed `(i0, i1 - i0)` pairs
/// (one 64-bit load per lane, bit-identical to scalar `tanh_n::<false>` / `logistic_n::<false>`).
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(crate) unsafe fn eval4_wasm<const LOGISTIC: bool>(
    x: core::arch::wasm32::v128,
    tp: *const u64,
) -> core::arch::wasm32::v128 {
    use core::arch::wasm32::*;
    let zero = f32x4_splat(0.0);
    let one = f32x4_splat(1.0);
    let limit = f32x4_splat((TABLE_SIZE - 1) as f32);
    let scaled = f32x4_mul(f32x4_abs(x), f32x4_splat(SCALE));
    let ge = f32x4_ge(scaled, limit);
    let safe = v128_bitselect(zero, scaled, ge);
    let indices = u32x4_trunc_sat_f32x4(safe);
    let frac = f32x4_sub(safe, f32x4_convert_u32x4(indices));
    let a = u32x4_extract_lane::<0>(indices) as usize;
    let b = u32x4_extract_lane::<1>(indices) as usize;
    let c = u32x4_extract_lane::<2>(indices) as usize;
    let d = u32x4_extract_lane::<3>(indices) as usize;
    // SAFETY: `safe < 4095.0` or `NaN` -> `indices` are in `0..=4094 < TABLE_SIZE`.
    let p01 = unsafe { v128_load64_lane::<1>(v128_load64_splat(tp.add(a)), tp.add(b)) };
    let p23 = unsafe { v128_load64_lane::<1>(v128_load64_splat(tp.add(c)), tp.add(d)) };
    let lo = i32x4_shuffle::<0, 2, 4, 6>(p01, p23);
    let diff = i32x4_shuffle::<1, 3, 5, 7>(p01, p23);
    let value = f32x4_add(lo, f32x4_mul(diff, frac));
    let value = v128_bitselect(one, value, ge);
    let negative = if LOGISTIC {
        f32x4_sub(one, value)
    } else {
        f32x4_neg(value)
    };
    v128_bitselect(negative, value, f32x4_lt(x, zero))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn apply(v: &mut [f32], logistic: bool) {
    use core::arch::wasm32::*;
    let mut groups = v.chunks_exact_mut(4);
    if logistic {
        let tp = LOGISTIC_P.as_ptr().cast::<u64>();
        for group in &mut groups {
            // SAFETY: each chunk has four f32 samples; `tp` points to `LOGISTIC_P`.
            unsafe {
                let x = v128_load(group.as_ptr().cast());
                v128_store(group.as_mut_ptr().cast(), eval4_wasm::<true>(x, tp));
            }
        }
    } else {
        let tp = TANH_P.as_ptr().cast::<u64>();
        for group in &mut groups {
            // SAFETY: each chunk has four f32 samples; `tp` points to `TANH_P`.
            unsafe {
                let x = v128_load(group.as_ptr().cast());
                v128_store(group.as_mut_ptr().cast(), eval4_wasm::<false>(x, tp));
            }
        }
    }
    apply_scalar_n::<false>(groups.into_remainder(), logistic);
}
