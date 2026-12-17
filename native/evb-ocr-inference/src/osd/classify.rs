// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/classify/adaptmatch.cpp, src/classify/intmatcher.cpp,
// src/classify/normmatch.cpp, src/classify/classify.cpp and related files listed in NOTICE
//   (c) Copyright Hewlett-Packard Company, 1988.
//   (C) Copyright 2006, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! The subset of the legacy static classifier used by OSD:
//! - adaptmatch.cpp: `AdaptiveClassifier` -> `DoAdaptiveMatch` (`tess_cn_matching = true`:
//!   `CharNormClassifier` only), `CharNormTrainingSample`, `MasterMatcher`,
//!   `ExpandShapesAndApplyCorrections` (no shape table), `ComputeCorrectedRating`, `AddNewResult`,
//!   `ClassifyAsNoise`, `RemoveBadMatches`, `RemoveExtraPuncs`, `ConvertMatchesToChoices`;
//!   classify.cpp `LargeSpeckle` / `AddLargeSpeckleTo`.
//! - intmatcher.cpp: `ClassPruner` (`PruneClasses`), `IntegerMatcher::Match` (integer evidence
//!   tables), `ApplyCNCorrection`.
//! - normmatch.cpp `ComputeNormMatch`, float2int.cpp `ComputeIntCharNormArray`.
//!
//! Parameters are the Tesseract defaults (osd.traineddata contains no configuration).
//! FMA fusion of float expressions follows the clang `-ffp-contract=on` rule (within a single expression
//! `a*b + c`); [`crate::act::fma_contract`] tells whether the reference build fuses.
use super::intfx::{FxInfo, IntFeature, STANDARD_FEATURE_LENGTH, extract_cn_features};
use super::model::{
    IntClass, MAX_NUM_CONFIGS, MAX_NUM_PROTOS, NUM_CP_BUCKETS, NUM_PP_BUCKETS, OsdModel,
    PROTOS_PER_PROTO_SET,
};
use super::poly::TBlob;
use crate::page::geom::int_cast_rounded;

// Tesseract parameter defaults
const MATCHER_BAD_MATCH_PAD: f64 = 0.15;
const MATCHER_AVG_NOISE_SIZE: f64 = 12.0;
const TESSEDIT_CLASS_MISS_SCALE: f64 = 0.00390625;
const CLASSIFY_ADAPTED_PRUNING_THRESHOLD: f64 = -1.0;
const CLASSIFY_CLASS_PRUNER_THRESHOLD: i32 = 229;
const CLASSIFY_CLASS_PRUNER_MULTIPLIER: i32 = 15;
const CLASSIFY_CP_CUTOFF_STRENGTH: i32 = 7;
const CLASSIFY_INTEGER_MATCHER_MULTIPLIER: i32 = 10;
const SPECKLE_LARGE_MAX_SIZE: f64 = 0.30;
const SPECKLE_RATING_PENALTY: f64 = 10.0;
const CERTAINTY_SCALE: f64 = 20.0;
const RATING_SCALE: f64 = 1.5;
const CLASSIFY_NORM_ADJ_MIDPOINT: f64 = 32.0;
/// normfeat.h / mfoutline.h
const LENGTH_COMPRESSION: f64 = 10.0;
const MF_SCALE_FACTOR: f32 = 0.5 / 128.0;
const K_BLN_BASELINE_OFFSET: i32 = 64;
const K_BLN_XHEIGHT: i32 = 128;
const MAX_MATCHES: usize = 10;
/// classify.h kBlankFontinfoId
const K_BLANK_FONTINFO_ID: i32 = -2;
/// UNICHAR_SPACE
const UNICHAR_SPACE: i32 = 0;

/// `a*b + c` with Tesseract's rounding on this target (clang: fused within a single expression).
#[inline(always)]
fn fma32(a: f32, b: f32, c: f32) -> f32 {
    if crate::act::fma_contract() {
        a.mul_add(b, c)
    } else {
        a * b + c
    }
}
#[inline(always)]
fn fma64(a: f64, b: f64, c: f64) -> f64 {
    if crate::act::fma_contract() {
        a.mul_add(b, c)
    } else {
        a * b + c
    }
}

/// UnicharRating
#[derive(Clone, Debug)]
pub struct UnicharRating {
    pub unichar_id: i32,
    pub rating: f32,
    pub config: u8,
    pub feature_misses: u16,
    /// (fontinfo_id, puan)
    pub fonts: Vec<(i32, u16)>,
}

/// The BLOB_CHOICE fields used by OSD
#[derive(Clone, Copy, Debug)]
pub struct BlobChoice {
    pub unichar_id: i32,
    pub rating: f32,
    pub certainty: f32,
    /// -1: large speckle (AddLargeSpeckleTo)
    pub script_id: i32,
    pub fontinfo_id: i32,
}

/// `IntegerMatcher::IntegerMatcher` similarity -> evidence table
pub(crate) fn similarity_evidence_table() -> [u8; 512] {
    let mut t = [0u8; 512];
    for (i, v) in t.iter_mut().enumerate() {
        let int_similarity = (i as u32) << (27 - 9);
        let similarity = int_similarity as f64 / 65536.0 / 65536.0;
        let mut evidence = similarity / (0.0075f32 as f64);
        evidence = 255.0 / fma64(evidence, evidence, 1.0);
        *v = (evidence + 0.5) as u8;
    }
    t
}

// ------------------------------------------------------------------ ClassPruner

/// `HeapSort(n, ra, rb)` (1-based arrays)
fn heap_sort(n: usize, ra: &mut [i32], rb: &mut [i32]) {
    let mut l = (n >> 1) + 1;
    let mut ir = n;
    loop {
        let (rra, rrb);
        if l > 1 {
            l -= 1;
            rra = ra[l];
            rrb = rb[l];
        } else {
            rra = ra[ir];
            rrb = rb[ir];
            ra[ir] = ra[1];
            rb[ir] = rb[1];
            ir -= 1;
            if ir == 1 {
                ra[1] = rra;
                rb[1] = rrb;
                return;
            }
        }
        let mut i = l;
        let mut j = l << 1;
        while j <= ir {
            if j < ir && ra[j] < ra[j + 1] {
                j += 1;
            }
            if rra < ra[j] {
                ra[i] = ra[j];
                rb[i] = rb[j];
                i = j;
                j += i;
            } else {
                j = ir + 1;
            }
        }
        ra[i] = rra;
        rb[i] = rrb;
    }
}

/// CP_RESULT_STRUCT
#[derive(Clone, Copy, Debug)]
pub struct CpResult {
    pub class: i32,
    pub rating: f32,
}

/// Class pruner bucket of the feature (`x`, `y`, `theta` each into 24 buckets)
#[inline]
fn cp_bucket(f: &IntFeature) -> usize {
    let x = (f.x as usize * NUM_CP_BUCKETS) >> 8;
    let y = (f.y as usize * NUM_CP_BUCKETS) >> 8;
    let th = (f.theta as usize * NUM_CP_BUCKETS) >> 8;
    (x * NUM_CP_BUCKETS + y) * NUM_CP_BUCKETS + th
}

/// `ClassPruner::ComputeScores`: the 2-bit pruner value of each class is summed for each feature.
///
/// SWAR: a pruner's two words for one bucket (32 classes × 2 bits) are a single `u64`; with `(w >> 2k) & 0x03..`
/// byte lane `i` carries the value of class `4i + k`. Four `u64` accumulators (k = 0..3) sum the 32 classes
/// in byte lanes; a byte takes at most 3 × 85 = 255, so every 85 features they are flushed into i32
/// counters. The integer sum is independent of order/grouping: the result is bit-exact with the scalar loop.
/// Rows are laid out bucket-first, so one contiguous row is read per feature; the pruner loop
/// vectorizes in the compiler (NEON 2×u64, AVX2 4×u64).
fn compute_scores(rows: &[u64], np: usize, features: &[IntFeature], class_count: &mut [i32]) {
    const M: u64 = 0x0303_0303_0303_0303;
    const FLUSH: usize = 85;
    let mut acc = vec![[0u64; 4]; np];
    let flush = |acc: &mut [[u64; 4]], class_count: &mut [i32]| {
        for (p, a) in acc.iter_mut().enumerate() {
            for (k, v) in a.iter_mut().enumerate() {
                for i in 0..8 {
                    class_count[p * 32 + i * 4 + k] += ((*v >> (8 * i)) & 0xff) as i32;
                }
                *v = 0;
            }
        }
    };
    for chunk in features.chunks(FLUSH) {
        for f in chunk {
            let b = cp_bucket(f);
            let row = &rows[b * np..(b + 1) * np];
            for (a, &w) in acc.iter_mut().zip(row) {
                a[0] += w & M;
                a[1] += (w >> 2) & M;
                a[2] += (w >> 4) & M;
                a[3] += (w >> 6) & M;
            }
        }
        flush(&mut acc, class_count);
    }
}

/// `Classify::PruneClasses` (keep_this = -1, no shape table, fragments off)
pub fn prune_classes(m: &OsdModel, features: &[IntFeature], norm_factors: &[u8]) -> Vec<CpResult> {
    let t = &m.templates;
    let max_classes = t.num_classes;
    let num_pruners = t.class_pruners.len();
    let n = (num_pruners * 32).max(max_classes.div_ceil(32) * 32);
    let mut class_count = vec![0i32; n];
    let num_features = features.len() as i32;
    compute_scores(&t.cp_rows, num_pruners, features, &mut class_count);
    // AdjustForExpectedNumFeatures(CharNormCutoffs, classify_cp_cutoff_strength)
    for (c, cc) in class_count.iter_mut().enumerate().take(max_classes) {
        let expected = m.cutoffs[c] as i32;
        if num_features < expected {
            let deficit = expected - num_features;
            *cc -= *cc * deficit / (num_features * CLASSIFY_CP_CUTOFF_STRENGTH + deficit);
        }
    }
    // DisableDisabledClasses: all classes enabled. DisableFragments:
    for (c, cc) in class_count.iter_mut().enumerate().take(max_classes) {
        if m.fragment.get(c).copied().unwrap_or(false) {
            *cc = 0;
        }
    }
    // NormalizeForXheight
    // pruner_norm_array: zero past the unicharset size (std::vector)
    let norm_count: Vec<i32> = (0..max_classes)
        .map(|c| {
            class_count[c]
                - ((CLASSIFY_CLASS_PRUNER_MULTIPLIER
                    * norm_factors.get(c).copied().unwrap_or(0) as i32)
                    >> 8)
        })
        .collect();
    // PruneAndSort(classify_class_pruner_threshold, -1, true)
    let mut max_count = 0;
    for (c, &nc) in norm_count.iter().enumerate() {
        if nc > max_count && !m.fragment.get(c).copied().unwrap_or(false) {
            max_count = nc;
        }
    }
    let mut threshold = (max_count * CLASSIFY_CLASS_PRUNER_THRESHOLD) >> 8;
    if threshold < 1 {
        threshold = 1;
    }
    let mut sort_key = vec![0i32; max_classes + 1];
    let mut sort_index = vec![0i32; max_classes + 1];
    let mut num_classes = 0usize;
    for (c, &nc) in norm_count.iter().enumerate() {
        if nc >= threshold {
            num_classes += 1;
            sort_index[num_classes] = c as i32;
            sort_key[num_classes] = nc;
        }
    }
    if num_classes > 1 {
        heap_sort(num_classes, &mut sort_key, &mut sort_index);
    }
    // SetupResults
    (0..num_classes)
        .map(|c| CpResult {
            class: sort_index[num_classes - c],
            rating: 1.0f32 - sort_key[num_classes - c] as f32 / (3.0f32 * num_features as f32),
        })
        .collect()
}

// ------------------------------------------------------------------ IntegerMatcher
struct Scratch {
    feature_evidence: [u8; MAX_NUM_CONFIGS],
    sum_feature_evidence: [i32; MAX_NUM_CONFIGS],
    proto_evidence: Vec<[u8; 24]>,
}

/// The insertion loop of `UpdateTablesForFeature` into the prototype evidence list:
/// ```text
/// for (k = 0; evidence > 0 && ProtoIndex > 0; ProtoIndex--, k++)
///   if (evidence > pe[k]) swap(evidence, pe[k]);
/// ```
/// `pe[..len]` is always sorted descending (starts with zero, `len` is constant for this prototype,
/// the loop is ordered insertion) and everything past `len` is 0. So the loop is identical to inserting at the
/// first position with `pe[k] < evidence` and shifting the rest by one (the last one drops); that position is the
/// number of elements greater than or equal to `evidence`. 24 bytes fit in two vector registers: counting + shifting + selection
/// are branchless (NEON / SSE2; portable version on other targets).
#[inline(always)]
fn insert_evidence(pe: &mut [u8; 24], evidence: u8, len: usize) {
    if evidence == 0 {
        return;
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: NEON always exists on aarch64; `pe` is 24 bytes (16 + 8 byte load/store).
    unsafe {
        insert_evidence_neon(pe, evidence, len)
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is the x86-64 base set; `pe` is 24 bytes.
    unsafe {
        insert_evidence_sse2(pe, evidence, len)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    insert_evidence_portable(pe, evidence, len)
}

/// Portable version (and the reference for the vectorized versions in tests); `evidence > 0`.
#[cfg_attr(any(target_arch = "aarch64", target_arch = "x86_64"), allow(dead_code))]
fn insert_evidence_portable(pe: &mut [u8; 24], evidence: u8, len: usize) {
    let p = pe.iter().filter(|&&v| v >= evidence).count();
    if p < len {
        pe.copy_within(p..len - 1, p + 1);
        pe[p] = evidence;
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const LANE_IDX: [u8; 24] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
];

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn insert_evidence_neon(pe: &mut [u8; 24], evidence: u8, len: usize) {
    use std::arch::aarch64::*;
    unsafe {
        let lo = vld1q_u8(pe.as_ptr());
        let hi = vld1_u8(pe.as_ptr().add(16));
        let e = vdupq_n_u8(evidence);
        // p = #(pe[k] >= evidence): mask bytes 0xff -> 1
        let c = vaddvq_u8(vshrq_n_u8::<7>(vcgeq_u8(lo, e))) as usize
            + vaddv_u8(vshr_n_u8::<7>(vcge_u8(hi, vget_low_u8(e)))) as usize;
        if c >= len {
            return;
        }
        // a copy shifted right by one: sh[k] = pe[k-1], sh[0] = 0
        let sh_lo = vextq_u8::<15>(vdupq_n_u8(0), lo);
        let sh_hi = vext_u8::<7>(vget_high_u8(lo), hi);
        let (p, l) = (vdupq_n_u8(c as u8), vdupq_n_u8(len as u8));
        let (ilo, ihi) = (
            vld1q_u8(LANE_IDX.as_ptr()),
            vld1_u8(LANE_IDX.as_ptr().add(16)),
        );
        // k < p: pe[k]; k == p: evidence; k < len: sh[k]; otherwise pe[k]
        let olo = vbslq_u8(
            vcltq_u8(ilo, p),
            lo,
            vbslq_u8(vceqq_u8(ilo, p), e, vbslq_u8(vcltq_u8(ilo, l), sh_lo, lo)),
        );
        let (p8, l8, e8) = (vget_low_u8(p), vget_low_u8(l), vget_low_u8(e));
        let ohi = vbsl_u8(
            vclt_u8(ihi, p8),
            hi,
            vbsl_u8(vceq_u8(ihi, p8), e8, vbsl_u8(vclt_u8(ihi, l8), sh_hi, hi)),
        );
        vst1q_u8(pe.as_mut_ptr(), olo);
        vst1_u8(pe.as_mut_ptr().add(16), ohi);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn insert_evidence_sse2(pe: &mut [u8; 24], evidence: u8, len: usize) {
    use std::arch::x86_64::*;
    unsafe {
        let lo = _mm_loadu_si128(pe.as_ptr() as *const __m128i);
        let hi = _mm_loadl_epi64(pe.as_ptr().add(16) as *const __m128i);
        let e = _mm_set1_epi8(evidence as i8);
        // a >= e (unsigned) <=> max(a, e) == a; the top 8 bytes of hi are 0 (evidence > 0: not counted)
        let ge_lo = _mm_cmpeq_epi8(_mm_max_epu8(lo, e), lo);
        let ge_hi = _mm_cmpeq_epi8(_mm_max_epu8(hi, e), hi);
        let c = (_mm_movemask_epi8(ge_lo) as u32).count_ones() as usize
            + (_mm_movemask_epi8(ge_hi) as u32 & 0xff).count_ones() as usize;
        if c >= len {
            return;
        }
        let sh_lo = _mm_slli_si128::<1>(lo);
        let sh_hi = _mm_or_si128(_mm_slli_si128::<1>(hi), _mm_srli_si128::<15>(lo));
        // lane indices < 24 < 128: signed comparison is enough
        let (p, l) = (_mm_set1_epi8(c as i8), _mm_set1_epi8(len as i8));
        let ilo = _mm_loadu_si128(LANE_IDX.as_ptr() as *const __m128i);
        let ihi = _mm_loadl_epi64(LANE_IDX.as_ptr().add(16) as *const __m128i);
        let sel = |m: __m128i, a: __m128i, b: __m128i| {
            _mm_or_si128(_mm_and_si128(m, a), _mm_andnot_si128(m, b))
        };
        let pick = |i: __m128i, v: __m128i, sh: __m128i| {
            sel(
                _mm_cmplt_epi8(i, p),
                v,
                sel(_mm_cmpeq_epi8(i, p), e, sel(_mm_cmplt_epi8(i, l), sh, v)),
            )
        };
        _mm_storeu_si128(pe.as_mut_ptr() as *mut __m128i, pick(ilo, lo, sh_lo));
        _mm_storel_epi64(
            pe.as_mut_ptr().add(16) as *mut __m128i,
            pick(ihi, hi, sh_hi),
        );
    }
}

/// `IntegerMatcher::UpdateTablesForFeature` (all prototype/configuration masks on)
fn update_tables_for_feature(se: &[u8; 512], c: &IntClass, f: &IntFeature, s: &mut Scratch) -> i32 {
    let nc = c.num_configs as usize;
    s.feature_evidence[..nc.min(MAX_NUM_CONFIGS)].fill(0);
    let xa = (f.x as usize >> 2) << 1;
    let ya = (NUM_PP_BUCKETS << 1) + ((f.y as usize >> 2) << 1);
    let ta = (NUM_PP_BUCKETS << 2) + ((f.theta as usize >> 2) << 1);
    let mut actual = 0usize;
    for ps in &c.proto_sets {
        for half in 0..2 {
            let proto_num = half * (PROTOS_PER_PROTO_SET >> 1);
            let mut word = ps.pruner[xa + half] & ps.pruner[ya + half] & ps.pruner[ta + half];
            while word != 0 {
                let bit = word.trailing_zeros() as usize;
                word &= word - 1;
                let proto = &ps.protos[proto_num + bit];
                let mut a3: i32 = ((proto.a as i32 * (f.x as i32 - 128)) * 2)
                    - (proto.b as i32 * (f.y as i32 - 128))
                    + (proto.c as i32 * 512);
                let mut m3: i32 = ((f.theta.wrapping_sub(proto.angle) as i8) as i32 * 128) * 2;
                if a3 < 0 {
                    a3 = !a3;
                }
                if m3 < 0 {
                    m3 = !m3;
                }
                // mult_trunc_shift_bits_ = 0
                if a3 as u32 > 16383 {
                    a3 = 16383;
                }
                if m3 as u32 > 16383 {
                    m3 = 16383;
                }
                let a4 = ((a3 * a3) as u32).wrapping_add((m3 * m3) as u32) >> 18;
                let evidence: u8 = if a4 > 511 { 0 } else { se[a4 as usize] };
                let mut config_word = proto.configs0;
                while config_word != 0 {
                    let ci = config_word.trailing_zeros() as usize;
                    config_word &= config_word - 1;
                    if evidence > s.feature_evidence[ci] {
                        s.feature_evidence[ci] = evidence;
                    }
                }
                let pid = actual + proto_num + bit;
                let mut proto_index = c.proto_lengths[pid];
                if proto_index > 24 {
                    proto_index = 24;
                }
                insert_evidence(&mut s.proto_evidence[pid], evidence, proto_index as usize);
            }
        }
        actual += PROTOS_PER_PROTO_SET;
    }
    let mut sum = 0;
    for ci in 0..nc {
        let e = s.feature_evidence[ci] as i32;
        sum += e;
        s.sum_feature_evidence[ci] += e;
    }
    sum
}

/// `IntegerMatcher::Match` (+ `UpdateSumOfProtoEvidences`, `NormalizeSums`, `FindBestMatch`)
fn integer_match(se: &[u8; 512], c: &IntClass, features: &[IntFeature]) -> UnicharRating {
    let nc = c.num_configs as usize;
    let np = c.num_protos as usize;
    let mut s = Scratch {
        feature_evidence: [0; MAX_NUM_CONFIGS],
        sum_feature_evidence: [0; MAX_NUM_CONFIGS],
        proto_evidence: vec![
            [0u8; 24];
            np.max(c.proto_sets.len() * PROTOS_PER_PROTO_SET)
                .min(MAX_NUM_PROTOS)
        ],
    };
    let mut misses: u16 = 0;
    for f in features {
        if update_tables_for_feature(se, c, f, &mut s) == 0 {
            misses = misses.wrapping_add(1);
        }
    }
    // UpdateSumOfProtoEvidences
    for (si, ps) in c.proto_sets.iter().enumerate() {
        let mut actual = si * PROTOS_PER_PROTO_SET;
        for proto in &ps.protos {
            if actual >= np {
                break;
            }
            let len = (c.proto_lengths[actual] as usize).min(24);
            let temp: i32 = s.proto_evidence[actual][..len]
                .iter()
                .map(|&v| v as i32)
                .sum();
            let mut cw = proto.configs0;
            let mut k = 0usize;
            while cw != 0 {
                if cw & 1 != 0 {
                    s.sum_feature_evidence[k] += temp;
                }
                k += 1;
                cw >>= 1;
            }
            actual += 1;
        }
    }
    // NormalizeSums
    let nf = features.len() as i32;
    for i in 0..nc.min(MAX_NUM_CONFIGS) {
        s.sum_feature_evidence[i] =
            (s.sum_feature_evidence[i] << 8) / (nf + c.config_lengths[i] as i32);
    }
    // FindBestMatch
    let mut best = 0;
    let mut config = 0u8;
    let mut fonts = Vec::with_capacity(nc);
    for ci in 0..nc.min(MAX_NUM_CONFIGS) {
        let r = s.sum_feature_evidence[ci];
        if r > best {
            config = ci as u8;
            best = r;
        }
        fonts.push((ci as i32, r as u16));
    }
    UnicharRating {
        unichar_id: 0,
        rating: best as f32 / 65536.0f32,
        config,
        feature_misses: misses,
        fonts,
    }
}

/// `IntegerMatcher::ApplyCNCorrection`
fn apply_cn_correction(
    rating: f32,
    blob_length: i32,
    normalization_factor: i32,
    matcher_multiplier: i32,
) -> f32 {
    let divisor = blob_length + matcher_multiplier;
    if divisor == 0 {
        1.0
    } else {
        fma32(
            rating,
            blob_length as f32,
            (matcher_multiplier * normalization_factor) as f32 / 256.0f32,
        ) / divisor as f32
    }
}

// ------------------------------------------------------------------ normalization match
/// `NormEvidenceOf` (classify_norm_adj_curl = 2)
fn norm_evidence_of(mut norm_adj: f32) -> f32 {
    norm_adj /= CLASSIFY_NORM_ADJ_MIDPOINT as f32;
    norm_adj = norm_adj * norm_adj;
    1.0 / (1.0 + norm_adj)
}

/// `Classify::ComputeNormMatch`. `feat` = [Y, Length, Rx, Ry].
fn compute_norm_match(m: &OsdModel, mut class_id: usize, feat: &[f32; 4]) -> f32 {
    if class_id >= m.us.len() {
        class_id = 0;
    }
    if class_id == 0 {
        let a = feat[1] * feat[1];
        let b = feat[2] * feat[2];
        let c = feat[3] * feat[3];
        let mtch = fma32(c, 8000.0, fma32(a, 500.0, b * 8000.0));
        return 1.0 - norm_evidence_of(mtch);
    }
    let protos = &m.norm_protos[class_id];
    if protos.is_empty() {
        return 1.0;
    }
    let mut best = f32::MAX;
    for p in protos {
        let mut delta = feat[0] - p.mean[0];
        let mut mtch = delta * delta * p.weight[0];
        delta = feat[2] - p.mean[2];
        mtch = fma32(delta * delta, p.weight[2], mtch);
        delta = feat[3] - p.mean[3];
        delta = delta * delta * p.weight[3];
        delta *= 0.125f32;
        mtch += delta;
        if mtch < best {
            best = mtch;
        }
    }
    1.0 - norm_evidence_of(best)
}

/// `ComputeIntCharNormArray`
fn compute_int_char_norm_array(m: &OsdModel, feat: &[f32; 4]) -> Vec<u8> {
    (0..m.us.len())
        .map(|i| {
            if i < m.templates.num_classes {
                ((256.0f32 * compute_norm_match(m, i, feat)) as i32).clamp(0, 255) as u8
            } else {
                255
            }
        })
        .collect()
}

// ------------------------------------------------------------------ ADAPT_RESULTS
struct AdaptResults {
    blob_length: i32,
    has_nonfragment: bool,
    best_rating: f32,
    matches: Vec<UnicharRating>,
}

impl AdaptResults {
    fn new() -> Self {
        AdaptResults {
            blob_length: i32::MAX,
            has_nonfragment: false,
            best_rating: 0.0,
            matches: Vec::new(),
        }
    }
}

/// `Classify::AddNewResult`
fn add_new_result(m: &OsdModel, r: &UnicharRating, res: &mut AdaptResults) {
    let old = res
        .matches
        .iter()
        .position(|x| x.unichar_id == r.unichar_id);
    if (r.rating as f64 + MATCHER_BAD_MATCH_PAD) < res.best_rating as f64
        || old.is_some_and(|o| r.rating <= res.matches[o].rating)
    {
        return;
    }
    let frag = m.fragment[r.unichar_id as usize];
    if !frag {
        res.has_nonfragment = true;
    }
    match old {
        Some(o) => res.matches[o].rating = r.rating,
        None => res.matches.push(r.clone()),
    }
    if r.rating > res.best_rating && !frag {
        res.best_rating = r.rating;
    }
}

fn sort_descending_rating(v: &mut [UnicharRating]) {
    v.sort_by(|a, b| {
        if a.rating != b.rating {
            b.rating
                .partial_cmp(&a.rating)
                .unwrap_or(std::cmp::Ordering::Equal)
        } else {
            a.unichar_id.cmp(&b.unichar_id)
        }
    });
}

/// `Classify::CharNormTrainingSample(false, -1, sample, results)`
pub fn char_norm_training_sample(
    m: &OsdModel,
    features: &[IntFeature],
    fx: &FxInfo,
) -> Vec<UnicharRating> {
    // TrainingSample::CopyFromFeatures cn_feature_
    let feat = [
        MF_SCALE_FACTOR * (fx.ymean - K_BLN_BASELINE_OFFSET) as f32,
        ((MF_SCALE_FACTOR * fx.length as f32) as f64 / LENGTH_COMPRESSION) as f32,
        MF_SCALE_FACTOR * fx.rx as f32,
        MF_SCALE_FACTOR * fx.ry as f32,
    ];
    let mut res = AdaptResults::new();
    // ActualOutlineLength(norm_feature) * 20 + 0.5f
    let actual_len = (feat[1] as f64 * LENGTH_COMPRESSION) as f32;
    res.blob_length = fma32(actual_len, 20.0, 0.5) as i32;
    let char_norm = compute_int_char_norm_array(m, &feat);
    let cp = prune_classes(m, features, &char_norm);
    // MasterMatcher
    for r in &cp {
        let class_id = r.class;
        let c = &m.templates.classes[class_id as usize];
        let mut ir = integer_match(&m.se_table, c, features);
        ir.unichar_id = class_id;
        // ExpandShapesAndApplyCorrections: configuration -> font id
        for f in &mut ir.fonts {
            f.0 = if c.font_set_id < 0 {
                K_BLANK_FONTINFO_ID
            } else {
                m.font_sets[c.font_set_id as usize][f.0 as usize]
            };
        }
        // ComputeCorrectedRating (classify_misfit_junk_penalty = 0)
        let cn_corrected = apply_cn_correction(
            (1.0 - ir.rating as f64) as f32,
            res.blob_length,
            char_norm[class_id as usize] as i32,
            CLASSIFY_INTEGER_MATCHER_MULTIPLIER,
        ) as f64;
        let miss_penalty = TESSEDIT_CLASS_MISS_SCALE * ir.feature_misses as f64;
        let mut result = 1.0 - (cn_corrected + miss_penalty + 0.0);
        if result < 0.0 {
            result = 0.0;
        }
        ir.rating = result as f32;
        add_new_result(m, &ir, &mut res);
    }
    let mut out = res.matches;
    if out.len() > 1 {
        sort_descending_rating(&mut out);
    }
    out
}

/// `strstr(hay, needle) != nullptr`
fn c_strstr(hay: &[u8], needle: &[u8]) -> bool {
    let needle = needle.split(|&b| b == 0).next().unwrap_or(b"");
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// `Classify::AdaptiveClassifier(blob, choices)` (OSD: `tess_cn_matching = true`). Blob
/// must be normalized.
pub fn adaptive_classifier(m: &OsdModel, blob: &TBlob) -> Vec<BlobChoice> {
    let mut res = AdaptResults::new();
    // DoAdaptiveMatch
    let (features, fx) = extract_cn_features(blob);
    if !features.is_empty() {
        // CharNormClassifier
        res.blob_length = int_cast_rounded(fx.length as f64 / STANDARD_FEATURE_LENGTH);
        for r in char_norm_training_sample(m, &features, &fx) {
            add_new_result(m, &r, &mut res);
        }
        if !res.has_nonfragment || res.matches.is_empty() {
            // ClassifyAsNoise
            let mut rating = (res.blob_length as f64 / MATCHER_AVG_NOISE_SIZE) as f32;
            rating *= rating;
            rating /= 1.0 + rating;
            let r = UnicharRating {
                unichar_id: UNICHAR_SPACE,
                rating: 1.0 - rating,
                config: 0,
                feature_misses: 0,
                fonts: Vec::new(),
            };
            add_new_result(m, &r, &mut res);
        }
    }
    // RemoveBadMatches (classify_bln_numeric_mode = false)
    let bad = (res.best_rating as f64 - MATCHER_BAD_MATCH_PAD) as f32;
    res.matches.retain(|x| x.rating >= bad);
    sort_descending_rating(&mut res.matches);
    // RemoveExtraPuncs
    const PUNC: &[u8] = b". , ; : / ` ~ ' - = \\ | \" ! _ ^";
    const DIGITS: &[u8] = b"0 1 2 3 4 5 6 7 8 9";
    let (mut punc, mut digit) = (0, 0);
    res.matches.retain(|x| {
        let u = m.unichar(x.unichar_id);
        let mut keep = true;
        if c_strstr(PUNC, u) {
            if punc >= 2 {
                keep = false;
            }
            punc += 1;
        } else if c_strstr(DIGITS, u) {
            if digit >= 1 {
                keep = false;
            }
            digit += 1;
        }
        keep
    });
    // ConvertMatchesToChoices (no shape table: at most MAX_MATCHES)
    let mut choices: Vec<BlobChoice> = Vec::new();
    let mut contains_nonfrag = false;
    let mut best_certainty = -f32::MAX;
    for r in &res.matches {
        let frag = m.fragment[r.unichar_id as usize];
        if choices.len() + 1 == MAX_MATCHES && !contains_nonfrag && frag {
            continue;
        }
        let (rating, certainty);
        if res.blob_length == 0 {
            certainty = -20.0f32;
            rating = 100.0f32;
        } else {
            let v = 1.0f32 - r.rating;
            rating = (v as f64 * (RATING_SCALE * res.blob_length as f64)) as f32;
            certainty = (v as f64 * -CERTAINTY_SCALE) as f32;
        }
        if certainty > best_certainty {
            best_certainty = certainty.min(CLASSIFY_ADAPTED_PRUNING_THRESHOLD as f32);
        }
        // BLOB_CHOICE::set_fonts: highest-rated font
        let (mut score1, mut font) = (0u16, -1i32);
        for &(fid, sc) in &r.fonts {
            if sc > score1 {
                score1 = sc;
                font = fid;
            }
        }
        choices.push(BlobChoice {
            unichar_id: r.unichar_id,
            rating,
            certainty,
            script_id: m.script_of[r.unichar_id as usize],
            fontinfo_id: font,
        });
        contains_nonfrag |= !frag;
        if choices.len() >= MAX_MATCHES {
            break;
        }
    }
    // LargeSpeckle || Choices->empty() -> AddLargeSpeckleTo
    let bb = blob.bounding_box();
    let speckle = K_BLN_XHEIGHT as f64 * SPECKLE_LARGE_MAX_SIZE;
    if ((bb.width() as f64) < speckle && (bb.height() as f64) < speckle) || choices.is_empty() {
        let bl = res.blob_length;
        let mut certainty = -CERTAINTY_SCALE as f32;
        let mut rating = (RATING_SCALE * bl as f64) as f32;
        if let (Some(w), true) = (choices.last(), bl > 0) {
            rating = (w.rating as f64 + SPECKLE_RATING_PENALTY) as f32;
            certainty = (-(rating as f64) * CERTAINTY_SCALE / (RATING_SCALE * bl as f64)) as f32;
        }
        choices.push(BlobChoice {
            unichar_id: UNICHAR_SPACE,
            rating,
            certainty,
            script_id: -1,
            fontinfo_id: -1,
        });
    }
    choices
}
