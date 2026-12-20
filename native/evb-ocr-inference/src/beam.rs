// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/lstm/recodebeam.cpp, src/lstm/recodebeam.h,
// src/ccutil/genericheap.h, src/ccutil/kdpair.h
//   (C) Copyright 2015, Google Inc.
//   Copyright 2012 Google Inc. All Rights Reserved.
//   (C) Copyright 2012, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! RecodeBeamSearch (recodebeam.cpp) port. Heap behaviour (GenericHeap), operation order and
//! float/double conversions are preserved bit-exact; thus the same path is chosen even for equal scores.
//! `lstm_choice_mode` (timestep alternatives, CTC symbol alternatives + secondary beams) and the
//! second-best path are also here.
use crate::dict::{DawgPosition, Dict, NO_PERM, TOP_CHOICE_PERM};
use crate::model::{Model, Unicharset};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

const MAX_CODE_LEN: usize = 9;
const NUM_LENGTHS: usize = MAX_CODE_LEN + 1;
const NC_ANYTHING: usize = 0;
const NC_ONLY_DUP: usize = 1;
const NC_NO_DUP: usize = 2;
const NC_COUNT: usize = 3;
const NUM_BEAMS: usize = 2 * NC_COUNT * NUM_LENGTHS;
const BEAM_WIDTHS: [usize; NUM_LENGTHS] = [5, 10, 16, 16, 16, 16, 16, 16, 16, 16];
const TN_TOP2: u8 = 0;
const TN_TOPN: u8 = 1;
const TN_ALSO_RAN: u8 = 2;
const TN_COUNT: u8 = 3;
pub const MIN_CERTAINTY: f32 = -20.0;
pub const INVALID: i32 = -1;
pub const UNICHAR_SPACE: i32 = 0;
const NONE: u32 = u32::MAX;

pub const DICT_RATIO: f64 = 2.25;
pub const CERT_OFFSET: f64 = -0.085;
/// linerec.cpp kCertaintyScale
pub const CERTAINTY_SCALE: f32 = 7.0;
/// linerec.cpp: kWorstDictCertainty / kCertaintyScale (float division)
pub fn worst_dict_cert() -> f32 {
    -25.0f32 / 7.0f32
}

#[inline]
fn beam_index(is_dawg: bool, cont: usize, length: usize) -> usize {
    ((is_dawg as usize) * NC_COUNT + cont) * NUM_LENGTHS + length
}
#[inline]
fn length_of(i: usize) -> usize {
    i % NUM_LENGTHS
}
#[inline]
fn cont_of(i: usize) -> usize {
    (i / NUM_LENGTHS) % NC_COUNT
}
#[inline]
fn is_dawg_of(i: usize) -> bool {
    i / (NUM_LENGTHS * NC_COUNT) > 0
}

/// NetworkIO::ProbToCertainty
#[inline]
pub fn prob_to_cert(p: f32) -> f32 {
    let min_prob = MIN_CERTAINTY.exp();
    if p > min_prob { p.ln() } else { MIN_CERTAINTY }
}
/// `float cert = ProbToCertainty(p) + cert_offset;` (double addition, converted to float)
#[inline]
fn cert_off(p: f32, off: f64) -> f32 {
    (prob_to_cert(p) as f64 + off) as f32
}

// ---------------------------------------------------------------- fast hash (recoder prefix tables)
/// FxHash-like multiplicative hash; for search speed only (does not affect table order).
#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);
impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u64(i as u32 as u64);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}
type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

// ---------------------------------------------------------------- RecodedCharID + recoder
#[derive(Clone, Copy, Debug)]
pub struct Code {
    len: u32,
    c: [i32; MAX_CODE_LEN],
}
impl Code {
    fn new() -> Self {
        Code {
            len: 0,
            c: [0; MAX_CODE_LEN],
        }
    }
    fn set(&mut self, i: usize, v: i32) {
        if i >= MAX_CODE_LEN {
            return;
        }
        self.c[i] = v;
        if self.len as usize <= i {
            self.len = i as u32 + 1;
        }
    }
    fn truncated(&self, len: usize) -> Self {
        let mut x = *self;
        x.len = len as u32;
        x
    }
}
impl PartialEq for Code {
    fn eq(&self, o: &Self) -> bool {
        self.len == o.len && self.c[..self.len as usize] == o.c[..o.len as usize]
    }
}
impl Eq for Code {}
impl std::hash::Hash for Code {
    fn hash<H: Hasher>(&self, h: &mut H) {
        h.write_u32(self.len);
        for &c in &self.c[..self.len as usize] {
            h.write_i32(c);
        }
    }
}

pub struct Recoder {
    pub code_range: i32,
    /// direct table for length-1 codes (skips the HashMap lookup; identical result)
    single: Vec<i32>,
    decoder: FxMap<Code, i32>,
    final_codes: FxMap<Code, Vec<i32>>,
    next_codes: FxMap<Code, Vec<i32>>,
    /// UNICHARSET `enabled` property (result of tessedit_char_whitelist / blacklist / unblacklist,
    /// `UNICHARSET::set_black_and_whitelist`). `None` = all enabled. RecodeBeamSearch::ContinueContext
    /// skips a disabled unichar at the last code (`!charset->get_enabled(unichar_id)`).
    enabled: Option<Vec<bool>>,
}
impl Recoder {
    /// Sets the unichar enabled mask (`params::set_black_and_whitelist`); `None` = all enabled.
    /// Must be called before sessions (BeamSearch) are created.
    pub fn set_enabled(&mut self, mask: Option<Vec<bool>>) {
        self.enabled = mask.filter(|m| m.iter().any(|&e| !e));
    }
    /// UNICHARSET::get_enabled
    #[inline]
    pub fn is_enabled(&self, uid: i32) -> bool {
        match &self.enabled {
            None => true,
            Some(m) => m.get(uid as usize).copied().unwrap_or(true),
        }
    }
    /// UnicharCompress::ComputeCodeRange + SetupDecoder
    pub fn new(encoder: &[Vec<i32>]) -> Self {
        let mut code_range = -1;
        for e in encoder {
            for &c in e {
                code_range = code_range.max(c);
            }
        }
        code_range += 1;
        let (mut decoder, mut final_codes, mut next_codes) = (
            FxMap::default(),
            FxMap::<Code, Vec<i32>>::default(),
            FxMap::<Code, Vec<i32>>::default(),
        );
        for (u, e) in encoder.iter().enumerate() {
            let mut code = Code::new();
            for (i, &v) in e.iter().enumerate() {
                code.set(i, v);
            }
            decoder.insert(code, u as i32);
            let mut len = e.len();
            if len == 0 {
                continue;
            }
            len -= 1;
            let prefix = code.truncated(len);
            if let Some(list) = final_codes.get_mut(&prefix) {
                if !list.contains(&e[len]) {
                    list.push(e[len]);
                }
            } else {
                final_codes.insert(prefix, vec![e[len]]);
                while len > 0 {
                    len -= 1;
                    let p = code.truncated(len);
                    if let Some(l) = next_codes.get_mut(&p) {
                        if !l.contains(&e[len]) {
                            l.push(e[len]);
                        }
                        break;
                    } else {
                        next_codes.insert(p, vec![e[len]]);
                    }
                }
            }
        }
        let mut single = vec![INVALID; code_range.max(0) as usize];
        for (c, &u) in decoder.iter() {
            if c.len == 1 {
                single[c.c[0] as usize] = u;
            }
        }
        Recoder {
            code_range,
            single,
            decoder,
            final_codes,
            next_codes,
            enabled: None,
        }
    }
    fn decode(&self, c: &Code) -> i32 {
        if c.len == 1 {
            return self.single.get(c.c[0] as usize).copied().unwrap_or(INVALID);
        }
        if c.len == 0 || c.len as usize > MAX_CODE_LEN {
            return INVALID;
        }
        *self.decoder.get(c).unwrap_or(&INVALID)
    }
}

// ---------------------------------------------------------------- GenericHeap bit-exact
#[derive(Clone, Copy)]
struct Entry<K: Copy> {
    key: K,
    data: u32,
}

/// `ComputeTopN` scan: the largest `top_n` outputs in a min-heap. Once the heap is full an element only
/// enters if `o > heap_min` and the threshold only grows; therefore if in a block of 8 no element
/// exceeds the threshold at the start of the block the whole block can be skipped (the comparison +
/// reduction vectorizes in the compiler; NaN is never `>`, exactly as in the scalar case). A block that
/// does exceed is processed scalar by scalar: the result is identical to the element-by-element loop.
fn top_n_scan(heap: &mut Heap<f32>, out: &[f32], top_n: usize, excluded: Option<&[i32]>) {
    let consider = |heap: &mut Heap<f32>, i: usize, o: f32| {
        if (heap.len() < top_n || o > heap.v[0].key)
            && excluded.is_none_or(|ex| !ex.contains(&(i as i32)))
        {
            heap.push(Entry {
                key: o,
                data: i as u32,
            });
            if heap.len() > top_n {
                heap.pop();
            }
        }
    };
    let n = out.len();
    let mut i = 0;
    while i < n && (top_n == 0 || heap.len() < top_n) {
        consider(heap, i, out[i]);
        i += 1;
    }
    while i + 8 <= n {
        let thr = heap.v[0].key;
        if any_gt8(&out[i..i + 8], thr) {
            for j in 0..8 {
                consider(heap, i + j, out[i + j]);
            }
        }
        i += 8;
    }
    if i < n {
        let thr = heap.v[0].key;
        if out[i..n].iter().any(|&o| o > thr) {
            for (j, &o) in out[i..n].iter().enumerate() {
                consider(heap, i + j, o);
            }
        }
    }
}

/// Branchless check whether any of 8 floats is strictly greater than `thr` (false for NaN).
#[inline(always)]
fn any_gt8(s: &[f32], thr: f32) -> bool {
    debug_assert_eq!(s.len(), 8);
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        // SAFETY: NEON is always available on aarch64 and `s.len() == 8`.
        unsafe {
            let p = s.as_ptr();
            let vthr = vdupq_n_f32(thr);
            let m0 = vcgtq_f32(vld1q_f32(p), vthr);
            let m1 = vcgtq_f32(vld1q_f32(p.add(4)), vthr);
            vmaxvq_u32(vorrq_u32(m0, m1)) != 0
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx") {
            // SAFETY: AVX checked above and `s.len() == 8`.
            return unsafe { any_gt8_avx(s.as_ptr(), thr) };
        }
        s.iter().any(|&o| o > thr)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
unsafe fn any_gt8_avx(p: *const f32, thr: f32) -> bool {
    use std::arch::x86_64::*;
    unsafe {
        let v = _mm256_loadu_ps(p);
        let m = _mm256_cmp_ps::<_CMP_GT_OQ>(v, _mm256_set1_ps(thr));
        _mm256_movemask_ps(m) != 0
    }
}

struct Heap<K: Copy + PartialOrd> {
    v: Vec<Entry<K>>,
}
impl<K: Copy + PartialOrd> Heap<K> {
    fn new() -> Self {
        Heap { v: Vec::new() }
    }
    fn len(&self) -> usize {
        self.v.len()
    }
    fn clear(&mut self) {
        self.v.clear()
    }
    fn parent(i: usize) -> isize {
        i.div_ceil(2) as isize - 1
    }
    fn sift_up(&mut self, mut hole: usize, p: Entry<K>) -> usize {
        while hole > 0 {
            let parent = Self::parent(hole) as usize;
            if p.key < self.v[parent].key {
                self.v[hole] = self.v[parent];
                hole = parent;
            } else {
                break;
            }
        }
        hole
    }
    fn sift_down(&mut self, mut hole: usize, p: Entry<K>) -> usize {
        let n = self.v.len();
        loop {
            let mut child = hole * 2 + 1;
            if child >= n {
                break;
            }
            if child + 1 < n && self.v[child + 1].key < self.v[child].key {
                child += 1;
            }
            if self.v[child].key < p.key {
                self.v[hole] = self.v[child];
                hole = child;
            } else {
                break;
            }
        }
        hole
    }
    fn push(&mut self, e: Entry<K>) {
        let hole = self.v.len();
        self.v.push(e);
        let h = self.sift_up(hole, e);
        self.v[h] = e;
    }
    fn pop(&mut self) -> Option<Entry<K>> {
        if self.v.is_empty() {
            return None;
        }
        let top = self.v[0];
        let new_size = self.v.len() - 1;
        if new_size > 0 {
            let hole_pair = self.v[new_size];
            self.v.truncate(new_size);
            let h = self.sift_down(0, hole_pair);
            self.v[h] = hole_pair;
        } else {
            self.v.clear();
        }
        Some(top)
    }
    fn reshuffle(&mut self, index: usize) {
        let hp = self.v[index];
        let i = self.sift_down(index, hp);
        let i = self.sift_up(i, hp);
        self.v[i] = hp;
    }
}

// ---------------------------------------------------------------- C++ std::sort emulation
/// `std::sort(best, greater_than)` in extractSymbolChoices is not stable; which node comes first for
/// equal scores depends on the platform's C++ library (macOS libc++, Linux libstdc++;
/// see `crate::cxxsort`).
fn cxx_small_sort<T: Copy>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    crate::cxxsort::sort(v, less)
}

// ---------------------------------------------------------------- nodes
#[derive(Clone)]
pub struct Node {
    pub code: i32,
    pub unichar_id: i32,
    pub permuter: u8,
    pub start_of_dawg: bool,
    pub start_of_word: bool,
    pub end_of_word: bool,
    pub duplicate: bool,
    pub certainty: f32,
    pub score: f32,
    pub prev: u32,
    /// active dawg positions: `pool[dawgs_start .. dawgs_start + dawgs_len]`; NONE = none (nullptr)
    pub dawgs_start: u32,
    pub dawgs_len: u32,
    pub code_hash: u64,
}

/// Dawg position range (in the pool); `None` = the node has no dawg
type DawgRange = Option<(u32, u32)>;

struct Step {
    beams: Vec<Heap<f64>>,
    best_initial: [u32; NC_COUNT],
}
impl Step {
    fn new() -> Self {
        Step {
            beams: (0..NUM_BEAMS).map(|_| Heap::new()).collect(),
            best_initial: [NONE; NC_COUNT],
        }
    }
    fn clear(&mut self) {
        self.beams.iter_mut().for_each(|b| b.clear());
        self.best_initial = [NONE; NC_COUNT];
    }
}

pub struct BeamSearch<'m> {
    recoder: &'m Recoder,
    us: &'m Unicharset,
    dict: Option<&'m Dict>,
    null_char: i32,
    simple_text: bool,
    space_delimited: bool,
    arena: Vec<Node>,
    steps: Vec<Step>,
    beam_size: usize,
    top_n_flags: Vec<u8>,
    top_code: i32,
    second_code: i32,
    top_heap: Heap<f32>,
    /// codes flagged in top_n_flags as other than TN_ALSO_RAN (only these are reset in the next step)
    flagged: Vec<u32>,
    // per-step caches (the result does not change; identical values are used in identical order)
    /// certainty caches: the value is valid iff the stamp == `stamp`
    cert1: Vec<f32>,
    cert_n: Vec<f32>,
    cert1_stamp: Vec<u32>,
    cert_n_stamp: Vec<u32>,
    stamp: u32,
    root_final_by_flag: [Vec<i32>; 3],
    root_next_by_flag: [Vec<i32>; 3],
    /// TN_ALSO_RAN lists are built lazily (only needed if the first two groups yield empty beams)
    also_ran_valid: bool,
    root_final: Vec<i32>,
    root_next: Vec<i32>,
    /// code -> position in root_final / root_next (u32::MAX if absent)
    root_final_pos: Vec<u32>,
    root_next_pos: Vec<u32>,
    /// dawg position pool (instead of `Rc<Vec>` per node); default_dawgs sits at the start
    pool: Vec<DawgPosition>,
    default_dawgs: Vec<DawgPosition>,
    // parameters
    dict_ratio: f64,
    cert_offset: f64,
    worst_dict_cert: f64,
    // ------------------------------------------------ lstm_choice_mode
    /// Tesseract `lstm_choice_mode` (0 = off; 1 and 2 produce the same data, only the output format differs)
    choice_mode: i32,
    /// Tesseract `lstm_choice_iterations` (number of secondary beams)
    choice_iterations: i32,
    /// SaveMostCertainChoices: per timestep (unichar id | -1 = "", probability)
    timesteps: Vec<Vec<(i32, f32)>>,
    sec_steps: Vec<Step>,
    sec_valid: bool,
    character_boundaries: Vec<i32>,
    excluded: Vec<Vec<i32>>,
    ctc_choices: Vec<Vec<(i32, f32)>>,
}

/// unichar-id output of one path (ExtractPathAsUnicharIds)
#[derive(Debug, Default, Clone)]
pub struct PathIds {
    pub unichar_ids: Vec<i32>,
    pub certs: Vec<f32>,
    pub ratings: Vec<f32>,
    pub xcoords: Vec<i32>,
}

/// Decoding result (ExtractBestPathAsUnicharIds + words)
#[derive(Debug, Default, Clone)]
pub struct LineResult {
    pub labels: Vec<i32>,
    pub label_x: Vec<i32>,
    pub unichar_ids: Vec<i32>,
    pub certs: Vec<f32>,
    pub ratings: Vec<f32>,
    pub xcoords: Vec<i32>,
    pub words: Vec<Word>,
    /// second-best path of ExtractBestPaths (Tesseract prints this only in debug mode)
    pub second: PathIds,
    /// calculateCharBoundaries: unichar boundaries (timestep; first 0, last = width)
    pub character_boundaries: Vec<i32>,
}

/// Choice list: (unichar text, score). In timesteps the score is a probability (>= 0.01),
/// in CTC symbol choices it is the ExtractPathAsUnicharIds rating (small = good).
pub type Choices = Vec<(String, f32)>;

#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    pub unichar_ids: Vec<i32>,
    pub certs: Vec<f32>,
    pub ratings: Vec<f32>,
    pub permuter: u8,
    pub space_certainty: f32,
    pub leading_space: bool,
    /// output timestep range of the word's first/last character
    pub start_x: i32,
    pub end_x: i32,
    /// lstm_choice_mode: WERD_RES::CTC_symbol_choices (alternatives per symbol; if there is a leading
    /// space the first element belongs to it — as in Tesseract)
    pub ctc_choices: Vec<Choices>,
    /// lstm_choice_mode: WERD_RES::segmented_timesteps (timesteps per symbol)
    pub segmented_timesteps: Vec<Vec<Choices>>,
    /// lstm_choice_mode: WERD_RES::timesteps (the concatenation of segmented_timesteps)
    pub timesteps: Vec<Choices>,
}

impl Word {
    /// WERD_CHOICE::certainty() (after FakeWordFromRatings; before SearchWords scaling):
    /// the smallest of the character certainties (FLT_MAX for an empty word)
    pub fn certainty(&self) -> f32 {
        let mut c = f32::MAX;
        for &x in &self.certs {
            if x < c {
                c = x;
            }
        }
        c
    }
    /// WERD_CHOICE::rating(): float sum of the character ratings
    pub fn rating(&self) -> f32 {
        let mut r = 0.0f32;
        for &x in &self.ratings {
            r += x;
        }
        r
    }
    /// best_choice certainty after Tesseract::SearchWords: min(space_certainty, certainty) * 7
    pub fn scaled_certainty(&self) -> f32 {
        let c = self.certainty();
        let m = if c < self.space_certainty {
            c
        } else {
            self.space_certainty
        };
        m * CERTAINTY_SCALE
    }
    /// Tesseract TSV/hOCR word confidence (0..100): LTRResultIterator::Confidence(RIL_WORD)
    /// = ClipToRange(100 + 5 * certainty, 0, 100)
    pub fn confidence(&self) -> f32 {
        let c = self.scaled_certainty();
        // on aarch64 compilers fuse `100 + 5 * c` into a single-rounding fmadd
        let v = crate::act::mul_add_at(crate::act::Site::WordConfidence, 100.0, 5.0, c);
        v.clamp(0.0, 100.0)
    }
    /// hOCR lstm_choice_mode=2 `x_confs`: ClipToRange(100 - lstm_rating_coefficient * rating, 0, 100)
    /// (Tesseract default coefficient 5.0; the expression is double, fused with fmsub on arm64)
    pub fn ctc_choice_confidence(rating: f32, lstm_rating_coefficient: f64) -> f32 {
        let c = crate::act::mul_add_at_f64(
            crate::act::Site::ChoiceConfidence,
            100.0,
            -lstm_rating_coefficient,
            rating as f64,
        ) as f32;
        c.clamp(0.0, 100.0)
    }
    /// hOCR lstm_choice_mode=1 `x_confs`: int(probability * 100)
    pub fn timestep_confidence(prob: f32) -> i32 {
        (prob * 100.0) as i32
    }
}

impl<'m> BeamSearch<'m> {
    pub fn new(m: &'m Model, recoder: &'m Recoder, use_dict: bool) -> Self {
        let dict = if use_dict { m.dict.as_ref() } else { None };
        Self::new_with(m, recoder, dict)
    }

    /// Construction with a dictionary outside the model (e.g. a `Dict` with a user dictionary loaded).
    pub fn new_with(m: &'m Model, recoder: &'m Recoder, dict: Option<&'m Dict>) -> Self {
        let root_final: Vec<i32> = recoder
            .final_codes
            .get(&Code::new())
            .cloned()
            .unwrap_or_default();
        let root_next: Vec<i32> = recoder
            .next_codes
            .get(&Code::new())
            .cloned()
            .unwrap_or_default();
        let pos_table = |v: &[i32]| {
            let mut t = vec![u32::MAX; recoder.code_range.max(0) as usize];
            for (i, &c) in v.iter().enumerate() {
                if (c as usize) < t.len() && t[c as usize] == u32::MAX {
                    t[c as usize] = i as u32;
                }
            }
            t
        };
        let (root_final_pos, root_next_pos) = (pos_table(&root_final), pos_table(&root_next));
        BeamSearch {
            recoder,
            us: &m.unicharset,
            dict,
            null_char: m.null_char,
            simple_text: m.simple_text,
            space_delimited: dict.is_none_or(|d| d.space_delimited_lang),
            arena: Vec::with_capacity(1 << 14),
            steps: vec![],
            beam_size: 0,
            top_n_flags: vec![],
            top_code: -1,
            second_code: -1,
            top_heap: Heap::new(),
            flagged: vec![],
            cert1: vec![],
            cert_n: vec![],
            cert1_stamp: vec![],
            cert_n_stamp: vec![],
            stamp: 0,
            root_final_by_flag: [vec![], vec![], vec![]],
            root_next_by_flag: [vec![], vec![], vec![]],
            also_ran_valid: false,
            root_final,
            root_next,
            root_final_pos,
            root_next_pos,
            pool: Vec::with_capacity(1 << 12),
            default_dawgs: dict.map(|d| d.default_dawgs()).unwrap_or_default(),
            dict_ratio: DICT_RATIO,
            cert_offset: CERT_OFFSET,
            worst_dict_cert: worst_dict_cert() as f64,
            choice_mode: 0,
            choice_iterations: 5,
            timesteps: vec![],
            sec_steps: vec![],
            sec_valid: false,
            character_boundaries: vec![],
            excluded: vec![],
            ctc_choices: vec![],
        }
    }

    /// Tesseract `lstm_choice_mode` / `lstm_choice_iterations`. When mode != 0 `decode` stores timestep
    /// alternatives and extracts the CTC symbol alternatives (with secondary beams); `result`
    /// distributes them to the words.
    pub fn set_choice_mode(&mut self, mode: i32, iterations: i32) {
        self.choice_mode = mode;
        self.choice_iterations = iterations;
    }

    pub fn decode(&mut self, probs: &[f32], nclass: usize) {
        self.beam_size = 0;
        self.arena.clear();
        self.pool.clear();
        self.pool.extend_from_slice(&self.default_dawgs);
        self.sec_valid = false;
        self.character_boundaries.clear();
        self.excluded.clear();
        self.ctc_choices.clear();
        let width = probs.len() / nclass;
        if self.choice_mode != 0 {
            self.timesteps.clear();
        }
        for t in 0..width {
            let row = &probs[t * nclass..(t + 1) * nclass];
            self.compute_top_n(row, BEAM_WIDTHS[0], None);
            self.fill_step_cache(row);
            self.decode_step(row, t);
            if self.choice_mode != 0 {
                self.save_most_certain_choices(row);
            }
        }
        if self.choice_mode != 0 && self.beam_size > 0 {
            // LSTMRecognizer::RecognizeLine: ExtractBestPathAsWords (character boundaries) + extractSymbolChoices
            let (best, _) = self.best_paths();
            let mut p = PathIds::default();
            let mut cb = vec![];
            self.path_as_unichar_ids(&best, &mut p, Some(&mut cb));
            self.character_boundaries = cb;
            self.extract_symbol_choices();
            for _ in 0..self.choice_iterations {
                self.decode_secondary_beams(probs, nclass);
                self.extract_symbol_choices();
            }
        }
    }

    /// RecodeBeamSearch::SaveMostCertainChoices
    fn save_most_certain_choices(&mut self, out: &[f32]) {
        let n = out.len();
        let mut choices: Vec<(i32, f32)> = vec![];
        for (i, &o) in out.iter().enumerate() {
            if o >= 0.01f32 {
                let id = if i + 2 >= n {
                    -1
                } else if i > 0 {
                    (i + 2) as i32
                } else {
                    i as i32
                };
                let mut pos = 0;
                while choices.len() > pos && choices[pos].1 > o {
                    pos += 1;
                }
                choices.insert(pos, (id, o));
            }
        }
        self.timesteps.push(choices);
    }

    /// UNICHARSET::id_to_unichar_ext (including the dictionary unicharset extended with patterns)
    fn unichar_ext(&self, id: i32) -> String {
        if id < 0 {
            return String::new();
        }
        if (id as usize) < self.us.s.len() {
            return crate::unichar::ext_repr(&self.us.s[id as usize]).to_string();
        }
        self.dict
            .map(|d| d.unicharset.id_to_unichar_ext(id).to_string())
            .unwrap_or_default()
    }

    /// Prepares the per-step caches. The root (length 0) final/next lists are filtered by flag; the
    /// TOP2/TOPN lists are built only from flagged (<= top_n + 1) codes, preserving the order in the recoder list.
    fn fill_step_cache(&mut self, out: &[f32]) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 || self.cert1.len() != out.len() {
            for v in [&mut self.cert1_stamp, &mut self.cert_n_stamp] {
                v.clear();
                v.resize(out.len(), 0);
            }
            self.cert1.resize(out.len(), 0.0);
            self.cert_n.resize(out.len(), 0.0);
            self.stamp = 1;
        }
        for f in 0..3 {
            self.root_final_by_flag[f].clear();
            self.root_next_by_flag[f].clear();
        }
        self.also_ran_valid = false;
        let mut fin: [(u32, i32); 16] = [(0, 0); 16];
        let mut nxt: [(u32, i32); 16] = [(0, 0); 16];
        let (mut nf, mut nn) = (0, 0);
        for &c in &self.flagged {
            let pf = self
                .root_final_pos
                .get(c as usize)
                .copied()
                .unwrap_or(u32::MAX);
            if pf != u32::MAX && !fin[..nf].iter().any(|x| x.0 == pf) && nf < 16 {
                fin[nf] = (pf, c as i32);
                nf += 1;
            }
            let pn = self
                .root_next_pos
                .get(c as usize)
                .copied()
                .unwrap_or(u32::MAX);
            if pn != u32::MAX && !nxt[..nn].iter().any(|x| x.0 == pn) && nn < 16 {
                nxt[nn] = (pn, c as i32);
                nn += 1;
            }
        }
        fin[..nf].sort_unstable_by_key(|x| x.0);
        nxt[..nn].sort_unstable_by_key(|x| x.0);
        for &(_, c) in &fin[..nf] {
            self.root_final_by_flag[self.top_n_flags[c as usize] as usize].push(c);
        }
        for &(_, c) in &nxt[..nn] {
            self.root_next_by_flag[self.top_n_flags[c as usize] as usize].push(c);
        }
    }

    /// Builds the TN_ALSO_RAN root lists (if needed).
    #[inline]
    fn ensure_also_ran(&mut self) {
        if self.also_ran_valid {
            return;
        }
        let a = TN_ALSO_RAN as usize;
        self.root_final_by_flag[a].clear();
        self.root_next_by_flag[a].clear();
        for &c in &self.root_final {
            if self.top_n_flags[c as usize] == TN_ALSO_RAN {
                self.root_final_by_flag[a].push(c);
            }
        }
        for &c in &self.root_next {
            if self.top_n_flags[c as usize] == TN_ALSO_RAN {
                self.root_next_by_flag[a].push(c);
            }
        }
        self.also_ran_valid = true;
    }

    #[inline]
    fn c1(&mut self, out: &[f32], code: i32) -> f32 {
        let i = code as usize;
        if self.cert1_stamp[i] == self.stamp {
            return self.cert1[i];
        }
        let v = cert_off(out[i], self.cert_offset);
        self.cert1[i] = v;
        self.cert1_stamp[i] = self.stamp;
        v
    }
    #[inline]
    fn cn(&mut self, out: &[f32], code: i32) -> f32 {
        let i = code as usize;
        if self.cert_n_stamp[i] == self.stamp {
            return self.cert_n[i];
        }
        let v = cert_off(out[i] + out[self.null_char as usize], self.cert_offset);
        self.cert_n[i] = v;
        self.cert_n_stamp[i] = self.stamp;
        v
    }

    /// ComputeTopN / ComputeSecTopN (`excluded` = excluded codes)
    fn compute_top_n(&mut self, out: &[f32], top_n: usize, excluded: Option<&[i32]>) {
        if self.top_n_flags.len() != out.len() {
            self.top_n_flags.clear();
            self.top_n_flags.resize(out.len(), TN_ALSO_RAN);
        } else {
            for &c in &self.flagged {
                self.top_n_flags[c as usize] = TN_ALSO_RAN;
            }
        }
        self.flagged.clear();
        self.top_code = -1;
        self.second_code = -1;
        self.top_heap.clear();
        top_n_scan(&mut self.top_heap, out, top_n, excluded);
        while let Some(e) = self.top_heap.pop() {
            self.flagged.push(e.data);
            if self.top_heap.len() > 1 {
                self.top_n_flags[e.data as usize] = TN_TOPN;
            } else {
                self.top_n_flags[e.data as usize] = TN_TOP2;
                if self.top_heap.len() == 0 {
                    self.top_code = e.data as i32;
                } else {
                    self.second_code = e.data as i32;
                }
            }
        }
        self.top_n_flags[self.null_char as usize] = TN_TOP2;
        self.flagged.push(self.null_char as u32);
    }

    fn decode_step(&mut self, out: &[f32], t: usize) {
        if t == self.steps.len() {
            self.steps.push(Step::new());
        }
        self.beam_size = t + 1;
        self.steps[t].clear();
        if t == 0 {
            self.continue_context(NONE, beam_index(false, NC_ANYTHING, 0), out, TN_TOP2, t);
            if self.dict.is_some() {
                self.continue_context(NONE, beam_index(true, NC_ANYTHING, 0), out, TN_TOP2, t);
            }
        } else {
            let mut total = 0;
            let mut tn = 0;
            let mut prevs_stack = [0u32; 16];
            let mut prevs_overflow: Vec<u32> = Vec::new();
            while tn < TN_COUNT && total == 0 {
                for index in 0..NUM_BEAMS {
                    let beam = &self.steps[t - 1].beams[index].v;
                    let nprev = beam.len();
                    if nprev == 0 {
                        continue;
                    }
                    if nprev <= prevs_stack.len() {
                        for (dst, e) in prevs_stack[..nprev].iter_mut().zip(beam.iter().rev()) {
                            *dst = e.data;
                        }
                        for &p in &prevs_stack[..nprev] {
                            self.continue_context(p, index, out, tn, t);
                        }
                    } else {
                        prevs_overflow.clear();
                        prevs_overflow.extend(beam.iter().rev().map(|e| e.data));
                        for &p in &prevs_overflow {
                            self.continue_context(p, index, out, tn, t);
                        }
                    }
                }
                for index in 0..NUM_BEAMS {
                    if cont_of(index) == NC_ANYTHING {
                        total += self.steps[t].beams[index].len();
                    }
                }
                tn += 1;
            }
            for c in 0..NC_COUNT {
                let bi = self.steps[t].best_initial[c];
                if bi != NONE {
                    self.push_node_if_better(BEAM_WIDTHS[0], bi, t, beam_index(true, c, 0));
                }
            }
        }
    }

    fn continue_context(&mut self, prev: u32, index: usize, out: &[f32], flag: u8, t: usize) {
        let mut prefix = Code::new();
        let mut full = Code::new();
        let mut previous = prev;
        let length = length_of(index);
        let use_dawgs = is_dawg_of(index);
        let prev_cont = cont_of(index);
        let null = self.null_char;
        let mut p = length as isize - 1;
        while p >= 0 && previous != NONE {
            while self.arena[previous as usize].duplicate
                || self.arena[previous as usize].code == null
            {
                previous = self.arena[previous as usize].prev;
                if previous == NONE {
                    break;
                }
            }
            if previous == NONE {
                return;
            }
            let pc = self.arena[previous as usize].code;
            prefix.set(p as usize, pc);
            full.set(p as usize, pc);
            previous = self.arena[previous as usize].prev;
            p -= 1;
        }
        let (dict_ratio, cert_offset, worst) = (
            self.dict_ratio as f32,
            self.cert_offset,
            self.worst_dict_cert as f32,
        );
        if prev != NONE && !self.simple_text {
            let (pcode, puid) = {
                let n = &self.arena[prev as usize];
                (n.code, n.unichar_id)
            };
            if self.top_n_flags[pcode as usize] == flag {
                if prev_cont != NC_NO_DUP {
                    let cert = self.c1(out, pcode);
                    self.push_dup_or_nodawg(
                        length,
                        true,
                        pcode,
                        puid,
                        cert,
                        worst,
                        dict_ratio,
                        use_dawgs,
                        NC_ANYTHING,
                        prev,
                        t,
                    );
                }
                if prev_cont == NC_ANYTHING && flag == TN_TOP2 && pcode != null {
                    let cert = self.cn(out, pcode);
                    self.push_dup_or_nodawg(
                        length, true, pcode, puid, cert, worst, dict_ratio, use_dawgs, NC_NO_DUP,
                        prev, t,
                    );
                }
            }
            if prev_cont == NC_ONLY_DUP {
                return;
            }
            if pcode != null && length > 0 && self.top_n_flags[null as usize] == flag {
                let cert = self.c1(out, null);
                self.push_dup_or_nodawg(
                    length,
                    false,
                    null,
                    INVALID,
                    cert,
                    worst,
                    dict_ratio,
                    use_dawgs,
                    NC_ANYTHING,
                    prev,
                    t,
                );
            }
        }
        let prev_code = if prev != NONE {
            self.arena[prev as usize].code
        } else {
            -1
        };
        if prefix.len == 0 && flag == TN_ALSO_RAN {
            self.ensure_also_ran();
        }
        // For the root prefix (length 0) the list pre-filtered by flag; otherwise the recoder table.
        let finals: std::borrow::Cow<[i32]> = if prefix.len == 0 {
            std::borrow::Cow::Owned(std::mem::take(&mut self.root_final_by_flag[flag as usize]))
        } else {
            match self.recoder.final_codes.get(&prefix) {
                Some(v) => std::borrow::Cow::Borrowed(v.as_slice()),
                None => std::borrow::Cow::Borrowed(&[][..]),
            }
        };
        for &code in finals.iter() {
            if self.top_n_flags[code as usize] != flag {
                continue;
            }
            if prev != NONE && prev_code == code && !self.simple_text {
                continue;
            }
            let mut cert = self.c1(out, code);
            if cert < MIN_CERTAINTY && code != null {
                continue;
            }
            full.set(length, code);
            let mut uid = self.recoder.decode(&full);
            if length == 0 && code == null {
                uid = INVALID;
            }
            if uid != INVALID && !self.recoder.is_enabled(uid) {
                continue; // disabled by tessedit_char_whitelist / blacklist
            }
            self.continue_unichar(
                code,
                uid,
                cert,
                worst,
                dict_ratio,
                use_dawgs,
                NC_ANYTHING,
                prev,
                t,
            );
            if flag == TN_TOP2 && code != null {
                if prev != NONE
                    && prev_cont == NC_ANYTHING
                    && prev_code != null
                    && ((prev_code == self.top_code && code == self.second_code)
                        || (code == self.top_code && prev_code == self.second_code))
                {
                    let mut prob = out[code as usize] + out[null as usize];
                    prob += out[prev_code as usize];
                    cert = cert_off(prob, cert_offset);
                } else {
                    cert = self.cn(out, code);
                }
                self.continue_unichar(
                    code,
                    uid,
                    cert,
                    worst,
                    dict_ratio,
                    use_dawgs,
                    NC_ONLY_DUP,
                    prev,
                    t,
                );
            }
        }
        if let std::borrow::Cow::Owned(v) = finals {
            self.root_final_by_flag[flag as usize] = v;
        }
        let nexts: std::borrow::Cow<[i32]> = if prefix.len == 0 {
            std::borrow::Cow::Owned(std::mem::take(&mut self.root_next_by_flag[flag as usize]))
        } else {
            match self.recoder.next_codes.get(&prefix) {
                Some(v) => std::borrow::Cow::Borrowed(v.as_slice()),
                None => std::borrow::Cow::Borrowed(&[][..]),
            }
        };
        for &code in nexts.iter() {
            if self.top_n_flags[code as usize] != flag {
                continue;
            }
            if prev != NONE && prev_code == code && !self.simple_text {
                continue;
            }
            let cert = self.c1(out, code);
            self.push_dup_or_nodawg(
                length + 1,
                false,
                code,
                INVALID,
                cert,
                worst,
                dict_ratio,
                use_dawgs,
                NC_ANYTHING,
                prev,
                t,
            );
            if flag == TN_TOP2 && code != null {
                let cert = if prev != NONE
                    && prev_cont == NC_ANYTHING
                    && prev_code != null
                    && ((prev_code == self.top_code && code == self.second_code)
                        || (code == self.top_code && prev_code == self.second_code))
                {
                    let mut prob = out[code as usize] + out[null as usize];
                    prob += out[prev_code as usize];
                    cert_off(prob, cert_offset)
                } else {
                    self.cn(out, code)
                };
                self.push_dup_or_nodawg(
                    length + 1,
                    false,
                    code,
                    INVALID,
                    cert,
                    worst,
                    dict_ratio,
                    use_dawgs,
                    NC_ONLY_DUP,
                    prev,
                    t,
                );
            }
        }
        if let std::borrow::Cow::Owned(v) = nexts {
            self.root_next_by_flag[flag as usize] = v;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn continue_unichar(
        &mut self,
        code: i32,
        uid: i32,
        cert: f32,
        worst: f32,
        dict_ratio: f32,
        use_dawgs: bool,
        cont: usize,
        prev: u32,
        t: usize,
    ) {
        if use_dawgs {
            if cert > worst {
                self.continue_dawg(code, uid, cert, cont, prev, t);
            }
        } else {
            self.push_if_better(
                BEAM_WIDTHS[0],
                code,
                uid,
                TOP_CHOICE_PERM,
                false,
                false,
                false,
                false,
                cert * dict_ratio,
                prev,
                None,
                t,
                beam_index(false, cont, 0),
            );
            if self.dict.is_some()
                && ((uid == UNICHAR_SPACE && cert > worst) || !self.us.is_space_delimited(uid))
            {
                let mut dawg_cert = cert;
                let perm;
                if uid == UNICHAR_SPACE {
                    perm = NO_PERM;
                } else {
                    perm = TOP_CHOICE_PERM;
                    dawg_cert *= dict_ratio;
                }
                self.push_initial_dawg_if_better(
                    code, uid, perm, false, false, dawg_cert, cont, prev, t,
                );
            }
        }
    }

    fn continue_dawg(&mut self, code: i32, uid: i32, cert: f32, cont: usize, prev: u32, t: usize) {
        let dawg_i = beam_index(true, cont, 0);
        let nodawg_i = beam_index(false, cont, 0);
        if uid == INVALID {
            self.push_if_better(
                BEAM_WIDTHS[0],
                code,
                uid,
                NO_PERM,
                false,
                false,
                false,
                false,
                cert,
                prev,
                None,
                t,
                dawg_i,
            );
            return;
        }
        let mut score = cert;
        if prev != NONE {
            score += self.arena[prev as usize].score;
        }
        {
            let dh = &self.steps[t].beams[dawg_i];
            let nh = &self.steps[t].beams[nodawg_i];
            if dh.len() >= BEAM_WIDTHS[0]
                && score <= self.arena[dh.v[0].data as usize].score
                && nh.len() >= BEAM_WIDTHS[0]
                && score <= self.arena[nh.v[0].data as usize].score
            {
                return;
            }
        }
        let mut uni_prev = prev;
        while uni_prev != NONE
            && (self.arena[uni_prev as usize].unichar_id == INVALID
                || self.arena[uni_prev as usize].duplicate)
        {
            uni_prev = self.arena[uni_prev as usize].prev;
        }
        let dict = self.dict.unwrap();
        if uid == UNICHAR_SPACE {
            if uni_prev != NONE && self.arena[uni_prev as usize].end_of_word {
                let perm = self.arena[uni_prev as usize].permuter;
                self.push_initial_dawg_if_better(
                    code, uid, perm, false, false, cert, cont, prev, t,
                );
                self.push_if_better(
                    BEAM_WIDTHS[0],
                    code,
                    uid,
                    perm,
                    false,
                    false,
                    false,
                    false,
                    cert,
                    prev,
                    None,
                    t,
                    nodawg_i,
                );
            }
            return;
        } else if uni_prev != NONE {
            let up = &self.arena[uni_prev as usize];
            if up.start_of_dawg
                && up.unichar_id != UNICHAR_SPACE
                && self.us.is_space_delimited(up.unichar_id)
                && self.us.is_space_delimited(uid)
            {
                return;
            }
        }
        let word_start;
        let active = if uni_prev == NONE {
            word_start = true;
            0..self.default_dawgs.len()
        } else {
            let up = &self.arena[uni_prev as usize];
            if up.dawgs_start == NONE {
                return;
            }
            word_start = up.start_of_dawg;
            up.dawgs_start as usize..(up.dawgs_start + up.dawgs_len) as usize
        };
        let (perm, valid_end, upd) = dict.letter_is_okay_pool(&mut self.pool, active, self.us, uid);
        if perm != NO_PERM {
            let range = Some((upd.start as u32, (upd.end - upd.start) as u32));
            let created = self.push_if_better(
                BEAM_WIDTHS[0],
                code,
                uid,
                perm,
                false,
                word_start,
                valid_end,
                false,
                cert,
                prev,
                range,
                t,
                dawg_i,
            );
            if !created && upd.end == self.pool.len() {
                // no node was created (in Tesseract updated_dawgs is deleted): roll the pool back
                self.pool.truncate(upd.start);
            }
            if valid_end && !self.space_delimited {
                self.push_initial_dawg_if_better(
                    code, uid, perm, word_start, true, cert, cont, prev, t,
                );
                self.push_if_better(
                    BEAM_WIDTHS[0],
                    code,
                    uid,
                    perm,
                    false,
                    word_start,
                    true,
                    false,
                    cert,
                    prev,
                    None,
                    t,
                    nodawg_i,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_initial_dawg_if_better(
        &mut self,
        code: i32,
        uid: i32,
        perm: u8,
        start: bool,
        end: bool,
        cert: f32,
        cont: usize,
        prev: u32,
        t: usize,
    ) {
        let mut score = cert;
        if prev != NONE {
            score += self.arena[prev as usize].score;
        }
        let bi = self.steps[t].best_initial[cont];
        if bi == NONE || score > self.arena[bi as usize].score {
            let hash = self.code_hash(code, false, prev);
            self.arena.push(Node {
                code,
                unichar_id: uid,
                permuter: perm,
                start_of_dawg: true,
                start_of_word: start,
                end_of_word: end,
                duplicate: false,
                certainty: cert,
                score,
                prev,
                dawgs_start: 0,
                dawgs_len: self.default_dawgs.len() as u32,
                code_hash: hash,
            });
            self.steps[t].best_initial[cont] = (self.arena.len() - 1) as u32;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_dup_or_nodawg(
        &mut self,
        length: usize,
        dup: bool,
        code: i32,
        uid: i32,
        mut cert: f32,
        worst: f32,
        dict_ratio: f32,
        use_dawgs: bool,
        cont: usize,
        prev: u32,
        t: usize,
    ) {
        let index = beam_index(use_dawgs, cont, length);
        let pperm = if prev != NONE {
            Some(self.arena[prev as usize].permuter)
        } else {
            None
        };
        if use_dawgs {
            if cert > worst {
                self.push_if_better(
                    BEAM_WIDTHS[length],
                    code,
                    uid,
                    pperm.unwrap_or(NO_PERM),
                    false,
                    false,
                    false,
                    dup,
                    cert,
                    prev,
                    None,
                    t,
                    index,
                );
            }
        } else {
            cert *= dict_ratio;
            if cert >= MIN_CERTAINTY || code == self.null_char {
                self.push_if_better(
                    BEAM_WIDTHS[length],
                    code,
                    uid,
                    pperm.unwrap_or(TOP_CHOICE_PERM),
                    false,
                    false,
                    false,
                    dup,
                    cert,
                    prev,
                    None,
                    t,
                    index,
                );
            }
        }
    }

    /// Returns: whether a new node was created
    #[allow(clippy::too_many_arguments)]
    fn push_if_better(
        &mut self,
        max_size: usize,
        code: i32,
        uid: i32,
        perm: u8,
        dawg_start: bool,
        word_start: bool,
        end: bool,
        dup: bool,
        cert: f32,
        prev: u32,
        dawgs: DawgRange,
        t: usize,
        hi: usize,
    ) -> bool {
        let mut score = cert;
        if prev != NONE {
            score += self.arena[prev as usize].score;
        }
        let heap = &self.steps[t].beams[hi];
        if heap.len() < max_size || score > self.arena[heap.v[0].data as usize].score {
            let hash = self.code_hash(code, dup, prev);
            let (dawgs_start, dawgs_len) = dawgs.unwrap_or((NONE, 0));
            self.arena.push(Node {
                code,
                unichar_id: uid,
                permuter: perm,
                start_of_dawg: dawg_start,
                start_of_word: word_start,
                end_of_word: end,
                duplicate: dup,
                certainty: cert,
                score,
                prev,
                dawgs_start,
                dawgs_len,
                code_hash: hash,
            });
            let ni = (self.arena.len() - 1) as u32;
            if self.update_if_matched(ni, t, hi) {
                return true;
            }
            let heap = &mut self.steps[t].beams[hi];
            heap.push(Entry {
                key: score as f64,
                data: ni,
            });
            if heap.len() > max_size {
                heap.pop();
            }
            return true;
        }
        false
    }

    fn push_node_if_better(&mut self, max_size: usize, ni: u32, t: usize, hi: usize) {
        let score = self.arena[ni as usize].score;
        let heap = &self.steps[t].beams[hi];
        if heap.len() < max_size || score > self.arena[heap.v[0].data as usize].score {
            if self.update_if_matched(ni, t, hi) {
                return;
            }
            let heap = &mut self.steps[t].beams[hi];
            heap.push(Entry {
                key: score as f64,
                data: ni,
            });
            if heap.len() > max_size {
                heap.pop();
            }
        }
    }

    fn update_if_matched(&mut self, ni: u32, t: usize, hi: usize) -> bool {
        let (code, hash, perm, sod, score) = {
            let n = &self.arena[ni as usize];
            (n.code, n.code_hash, n.permuter, n.start_of_dawg, n.score)
        };
        let heap = &mut self.steps[t].beams[hi];
        for i in 0..heap.v.len() {
            let n = &self.arena[heap.v[i].data as usize];
            if n.code == code && n.code_hash == hash && n.permuter == perm && n.start_of_dawg == sod
            {
                if score > n.score {
                    heap.v[i].data = ni;
                    heap.v[i].key = score as f64;
                    heap.reshuffle(i);
                }
                return true;
            }
        }
        false
    }

    fn code_hash(&self, code: i32, dup: bool, prev: u32) -> u64 {
        let mut hash = if prev == NONE {
            0
        } else {
            self.arena[prev as usize].code_hash
        };
        if !dup && code != self.null_char {
            let nc = self.recoder.code_range as u64;
            let carry = ((hash >> 32).wrapping_mul(nc)) >> 32;
            hash = hash.wrapping_mul(nc);
            hash = hash.wrapping_add(carry);
            hash = hash.wrapping_add(code as i64 as u64);
        }
        hash
    }

    // ------------------------------------------------------------ secondary beams (lstm_choice_mode)
    /// RecodeBeamSearch::DecodeSecondaryBeams: re-decode per character bucket with the excluded codes.
    fn decode_secondary_beams(&mut self, probs: &[f32], nclass: usize) {
        self.sec_valid = false;
        if self.character_boundaries.len() < 2 {
            return;
        }
        let width = probs.len() / nclass;
        // DecodeSecondaryStep = DecodeStep (on secondary_beam_, with beam_size_ unchanged)
        std::mem::swap(&mut self.steps, &mut self.sec_steps);
        let saved_beam_size = self.beam_size;
        let excluded = std::mem::take(&mut self.excluded);
        let mut bucket = 0usize;
        for t in 0..width {
            while bucket + 1 < self.character_boundaries.len()
                && t as i32 >= self.character_boundaries[bucket + 1]
            {
                bucket += 1;
            }
            let row = &probs[t * nclass..(t + 1) * nclass];
            let ex: &[i32] = excluded.get(bucket).map_or(&[][..], |v| v.as_slice());
            self.compute_top_n(row, BEAM_WIDTHS[0], Some(ex));
            self.fill_step_cache(row);
            self.decode_step(row, t);
        }
        self.excluded = excluded;
        self.beam_size = saved_beam_size;
        std::mem::swap(&mut self.steps, &mut self.sec_steps);
        self.sec_valid = true;
    }

    /// RecodeBeamSearch::extractSymbolChoices
    fn extract_symbol_choices(&mut self) {
        if self.character_boundaries.len() < 2 {
            return;
        }
        let use_sec = self.sec_valid;
        self.character_boundaries[0] = 0;
        let null = self.null_char;
        for j in 1..self.character_boundaries.len() {
            let backpath =
                (self.character_boundaries[j] - self.character_boundaries[j - 1]) as usize;
            let steps = if use_sec {
                &self.sec_steps
            } else {
                &self.steps
            };
            // beams_->heap(): beam number 0 (no dictionary, NC_ANYTHING, length 0), in heap vector order
            let heap = &steps[(self.character_boundaries[j] - 1) as usize].beams[0].v;
            let mut best: Vec<u32> = vec![];
            for e in heap {
                let (mut node, mut back) = (e.data, 0usize);
                let mut valid = false;
                while node != NONE && back < backpath {
                    let n = &self.arena[node as usize];
                    if n.code != null && n.unichar_id != INVALID {
                        valid = true;
                        break;
                    }
                    node = n.prev;
                    back += 1;
                }
                if valid {
                    best.push(e.data);
                }
            }
            let mut p = PathIds::default();
            let mut path_nodes: Vec<u32> = vec![];
            if !best.is_empty() {
                let arena = &self.arena;
                cxx_small_sort(&mut best, |a, b| {
                    arena[*a as usize].score > arena[*b as usize].score
                });
                // ExtractPath(best[0], &best_nodes, backpath)
                let mut n = best[0];
                while n != NONE && path_nodes.len() < backpath {
                    path_nodes.push(n);
                    n = self.arena[n as usize].prev;
                }
                path_nodes.reverse();
                self.path_as_unichar_ids(&path_nodes, &mut p, None);
            }
            if !p.unichar_ids.is_empty() {
                let mut best_pos = 0;
                for i in 1..p.unichar_ids.len() {
                    if p.ratings[i] < p.ratings[best_pos] {
                        best_pos = i;
                    }
                }
                let mut ex: Vec<i32> = vec![];
                for &bn in &path_nodes {
                    let c = self.arena[bn as usize].code;
                    if c != null && !ex.contains(&c) {
                        ex.push(c);
                    }
                }
                if j - 1 < self.excluded.len() {
                    for c in ex {
                        if !self.excluded[j - 1].contains(&c) {
                            self.excluded[j - 1].push(c);
                        }
                    }
                } else {
                    self.excluded.push(ex);
                }
                let ch = (p.unichar_ids[best_pos], p.ratings[best_pos]);
                if j - 1 < self.ctc_choices.len() {
                    self.ctc_choices[j - 1].push(ch);
                } else {
                    self.ctc_choices.push(vec![ch]);
                }
            } else {
                if j > self.excluded.len() {
                    self.excluded.push(vec![]);
                }
                if j > self.ctc_choices.len() {
                    self.ctc_choices.push(vec![]);
                }
            }
        }
        self.sec_valid = false;
    }

    // ------------------------------------------------------------ path extraction
    fn best_paths(&self) -> (Vec<u32>, Vec<u32>) {
        let last = &self.steps[self.beam_size - 1];
        let (mut best, mut second) = (NONE, NONE);
        for c in 0..NC_COUNT {
            if c == NC_ONLY_DUP {
                continue;
            }
            for is_dawg in [false, true] {
                let bi = beam_index(is_dawg, c, 0);
                for e in &last.beams[bi].v {
                    let node = e.data;
                    if is_dawg {
                        let mut dn = node;
                        while dn != NONE
                            && (self.arena[dn as usize].unichar_id == INVALID
                                || self.arena[dn as usize].duplicate)
                        {
                            dn = self.arena[dn as usize].prev;
                        }
                        if dn == NONE
                            || (!self.arena[dn as usize].end_of_word
                                && self.arena[dn as usize].unichar_id != UNICHAR_SPACE)
                        {
                            continue;
                        }
                    }
                    let s = self.arena[node as usize].score;
                    if best == NONE || s > self.arena[best as usize].score {
                        second = best;
                        best = node;
                    } else if second == NONE || s > self.arena[second as usize].score {
                        second = node;
                    }
                }
            }
        }
        (self.path(best), self.path(second))
    }
    fn path(&self, mut n: u32) -> Vec<u32> {
        let mut v = vec![];
        while n != NONE {
            v.push(n);
            n = self.arena[n as usize].prev;
        }
        v.reverse();
        v
    }

    /// ExtractPathAsUnicharIds (+ optional calculateCharBoundaries)
    fn path_as_unichar_ids(&self, best: &[u32], r: &mut PathIds, bounds: Option<&mut Vec<i32>>) {
        let (ids, certs, ratings, xs) = (
            &mut r.unichar_ids,
            &mut r.certs,
            &mut r.ratings,
            &mut r.xcoords,
        );
        let width = best.len();
        let node = |i: usize| &self.arena[best[i] as usize];
        let (mut starts, mut ends): (Vec<i32>, Vec<i32>) = (vec![], vec![]);
        let mut t = 0;
        while t < width {
            let mut certainty = 0.0f64;
            let mut rating = 0.0f64;
            while t < width && node(t).unichar_id == INVALID {
                let c = node(t).certainty as f64;
                t += 1;
                if c < certainty {
                    certainty = c;
                }
                rating -= c;
            }
            starts.push(t as i32);
            if t < width {
                let uid = node(t).unichar_id;
                if uid == UNICHAR_SPACE && !certs.is_empty() && node(t).permuter != NO_PERM {
                    if certainty < *certs.last().unwrap() as f64 {
                        *certs.last_mut().unwrap() = certainty as f32;
                    }
                    *ratings.last_mut().unwrap() =
                        (*ratings.last().unwrap() as f64 + rating) as f32;
                    certainty = 0.0;
                    rating = 0.0;
                }
                ids.push(uid);
                xs.push(t as i32);
                loop {
                    let c = node(t).certainty as f64;
                    t += 1;
                    if c < certainty || (uid == UNICHAR_SPACE && node(t - 1).permuter == NO_PERM) {
                        certainty = c;
                    }
                    rating -= c;
                    if !(t < width && node(t).duplicate) {
                        break;
                    }
                }
                ends.push(t as i32);
                certs.push(certainty as f32);
                ratings.push(rating as f32);
            } else if !certs.is_empty() {
                if certainty < *certs.last().unwrap() as f64 {
                    *certs.last_mut().unwrap() = certainty as f32;
                }
                *ratings.last_mut().unwrap() = (*ratings.last().unwrap() as f64 + rating) as f32;
            }
        }
        starts.push(width as i32);
        if let Some(cb) = bounds {
            // calculateCharBoundaries
            cb.clear();
            cb.push(0);
            for i in 0..ends.len() {
                let middle = (starts[i + 1] - ends[i]) / 2;
                cb.push(ends[i] + middle);
            }
            cb.pop();
            cb.push(width as i32);
        }
        xs.push(width as i32);
    }

    /// ExtractBestPathAsLabels + ExtractBestPathAsUnicharIds + ExtractBestPathAsWords
    /// (+ alternatives per word if lstm_choice_mode is on)
    pub fn result(&self) -> LineResult {
        let mut r = LineResult::default();
        if self.beam_size == 0 {
            return r;
        }
        let (best, second) = self.best_paths();
        // labels
        let width = best.len();
        let mut t = 0;
        while t < width {
            let label = self.arena[best[t] as usize].code;
            if label != self.null_char {
                r.labels.push(label);
                r.label_x.push(t as i32);
            }
            t += 1;
            while t < width && !self.simple_text && self.arena[best[t] as usize].code == label {
                t += 1;
            }
        }
        r.label_x.push(width as i32);
        let mut p = PathIds::default();
        self.path_as_unichar_ids(&best, &mut p, Some(&mut r.character_boundaries));
        (r.unichar_ids, r.certs, r.ratings, r.xcoords) =
            (p.unichar_ids, p.certs, p.ratings, p.xcoords);
        self.path_as_unichar_ids(&second, &mut r.second, None);
        // words
        let n = r.unichar_ids.len();
        let (ids, certs, xs) = (&r.unichar_ids, &r.certs, &r.xcoords);
        let mut word_end;
        let mut prev_space_cert = 0.0f32;
        let mut word_start = 0;
        while word_start < n {
            word_end = word_start + 1;
            while word_end < n {
                if ids[word_end] == UNICHAR_SPACE {
                    break;
                }
                let bn = &self.arena[best[xs[word_end] as usize] as usize];
                if bn.start_of_word {
                    break;
                }
                if bn.permuter == TOP_CHOICE_PERM
                    && (!self.us.is_space_delimited(ids[word_end])
                        || !self.us.is_space_delimited(ids[word_end - 1]))
                {
                    break;
                }
                word_end += 1;
            }
            let space_cert = if word_end < n && ids[word_end] == UNICHAR_SPACE {
                certs[word_end]
            } else {
                0.0
            };
            let leading_space = word_start > 0 && ids[word_start - 1] == UNICHAR_SPACE;
            let mut text = String::new();
            for i in word_start..word_end {
                text.push_str(&self.us.s[ids[i] as usize]);
            }
            let perm = self.arena[best[xs[word_end - 1] as usize] as usize].permuter;
            r.words.push(Word {
                text,
                unichar_ids: ids[word_start..word_end].to_vec(),
                certs: certs[word_start..word_end].to_vec(),
                ratings: r.ratings[word_start..word_end].to_vec(),
                permuter: perm,
                // std::min(space_cert, prev_space_cert)
                space_certainty: if prev_space_cert < space_cert {
                    prev_space_cert
                } else {
                    space_cert
                },
                leading_space,
                start_x: xs[word_start],
                end_x: xs[word_end],
                ctc_choices: vec![],
                segmented_timesteps: vec![],
                timesteps: vec![],
            });
            prev_space_cert = space_cert;
            if word_end < n && ids[word_end] == UNICHAR_SPACE {
                word_end += 1;
            }
            word_start = word_end;
        }
        if self.choice_mode != 0 {
            self.assign_choices(&mut r.words);
        }
        r
    }

    /// LSTMRecognizer::RecognizeLine's lstm_choice_mode branch: segmentTimestepsByCharacters + distribution to words
    fn assign_choices(&self, words: &mut [Word]) {
        let cb = &self.character_boundaries;
        let conv = |v: &[(i32, f32)]| -> Choices {
            v.iter().map(|&(id, p)| (self.unichar_ext(id), p)).collect()
        };
        let mut segmented: Vec<Vec<Choices>> = vec![];
        for i in 1..cb.len() {
            let mut seg = vec![];
            for j in cb[i - 1]..cb[i] {
                seg.push(
                    self.timesteps
                        .get(j as usize)
                        .map_or_else(Vec::new, |v| conv(v)),
                );
            }
            segmented.push(seg);
        }
        let mut char_it = 0usize;
        for w in words.iter_mut() {
            // WERD_RES::end = word_end - word_start + leading_space
            let end = w.unichar_ids.len() + w.leading_space as usize;
            for _ in 0..end {
                if char_it < self.ctc_choices.len() {
                    w.ctc_choices.push(conv(&self.ctc_choices[char_it]));
                }
                if char_it < segmented.len() {
                    w.segmented_timesteps.push(segmented[char_it].clone());
                }
                char_it += 1;
            }
            w.timesteps = w.segmented_timesteps.iter().flatten().cloned().collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_gt8_matches_scalar_including_nan_and_ties() {
        let cases: &[([f32; 8], f32)] = &[
            ([0.0; 8], 0.0),
            ([-0.0; 8], 0.0),
            ([0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8], 0.8),
            ([0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.81], 0.8),
            ([0.81, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8], 0.8),
            ([f32::NAN; 8], -1.0),
            ([f32::NEG_INFINITY; 8], f32::NEG_INFINITY),
            ([f32::NAN, -10.0, 0.0, 0.5, f32::NAN, -0.0, 0.4, 0.6], 0.55),
            ([f32::NAN, -10.0, 0.0, 0.5, f32::NAN, -0.0, 0.4, 0.5], 0.5),
        ];
        for &(vals, thr) in cases {
            let want = vals.iter().any(|&o| o > thr);
            assert_eq!(any_gt8(&vals, thr), want, "vals={vals:?} thr={thr}");
        }
    }
}
