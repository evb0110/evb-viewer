// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/cjkpitch.cpp
//   Copyright 2011 Google Inc. All Rights Reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Port of cjkpitch.cpp: `compute_fixed_pitch_cjk` (`textord_use_cjk_fp_model`; chi_*, jpn*). `FPAnalyzer`,
//! `FPRow`, `FPChar`, `SimpleStats`, `LocalCorrelation`. `textord_space_size_is_variable` off (default).
//! float/double types and libtesseract's FMA contractions (per the disassembly) are preserved.

use super::blobbox::{FlowType, Heap, PitchType};
use super::elist::EIt;
use super::geom::{ICoord, TBox};
use crate::act::ContractFma;

/// kFPTolerance
const K_FP_TOLERANCE: f32 = 0.1;
/// kFixedPitchThreshold
const K_FIXED_PITCH_THRESHOLD: f32 = 0.35;

/// `SimpleStats`
#[derive(Clone, Default)]
struct SimpleStats {
    finalized: bool,
    values: Vec<f32>,
}

impl SimpleStats {
    fn clear(&mut self) {
        self.values.clear();
        self.finalized = false;
    }
    fn add(&mut self, v: f32) {
        self.values.push(v);
        self.finalized = false;
    }
    fn finish(&mut self) {
        super::sort::sort(&mut self.values, |a, b| a < b);
        self.finalized = true;
    }
    fn ile(&mut self, frac: f64) -> f32 {
        if !self.finalized {
            self.finish();
        }
        let v = &self.values;
        if v.is_empty() {
            return 0.0;
        }
        if frac >= 1.0 {
            return v[v.len() - 1];
        }
        if frac <= 0.0 || v.len() == 1 {
            return v[0];
        }
        let n = (v.len() - 1) as f64;
        let index = (n * frac) as i32;
        // clang: fnmsub (n * frac - index, single rounding), fmadd
        let reminder = n.fma_c(frac, -(index as f64)) as f32;
        v[index as usize].fma_c(1.0 - reminder, v[index as usize + 1] * reminder)
    }
    fn median(&mut self) -> f32 {
        self.ile(0.5)
    }
    fn minimum(&mut self) -> f32 {
        if !self.finalized {
            self.finish();
        }
        if self.values.is_empty() {
            0.0
        } else {
            self.values[0]
        }
    }
    fn empty(&self) -> bool {
        self.values.is_empty()
    }
    fn size(&self) -> i32 {
        self.values.len() as i32
    }
}

/// `LocalCorrelation::float_pair`
#[derive(Clone, Copy)]
struct FloatPair {
    x: f32,
    y: f32,
    vote: i32,
}

/// `LocalCorrelation`
#[derive(Default)]
struct LocalCorrelation {
    finalized: bool,
    values: Vec<FloatPair>,
}

impl LocalCorrelation {
    fn finish(&mut self) {
        super::sort::sort(&mut self.values, |a, b| a.x < b.x);
        self.finalized = true;
    }
    fn add(&mut self, x: f32, y: f32, vote: i32) {
        self.values.push(FloatPair { x, y, vote });
        self.finalized = false;
    }
    fn estimate_y_for(&self, x: f32, r: f32) -> f32 {
        assert!(self.finalized);
        let v = &self.values;
        let (mut start, mut end) = (0usize, v.len());
        while start < v.len() && v[start].x < x * (1.0 - r) {
            start += 1;
        }
        while end > 0 && v[end - 1].x > x * (1.0 + r) {
            end -= 1;
        }
        if start >= end {
            start = 0;
            end = v.len();
        }
        let mut rc = 0f32;
        let mut vote = 0i32;
        for p in &v[start..end] {
            rc += p.vote as f32 * x * p.y / p.x;
            vote += p.vote;
        }
        if vote == 0 { 0.0 } else { rc / vote as f32 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Alignment {
    Unknown,
    Good,
    Bad,
}

/// `FPChar`
#[derive(Clone, Copy)]
struct FPChar {
    bx: TBox,
    real_body: TBox,
    num_blobs: i32,
    max_gap: i32,
    fin: bool,
    alignment: Alignment,
    merge_to_prev: bool,
    delete_flag: bool,
}

impl FPChar {
    fn new(bx: TBox) -> FPChar {
        FPChar {
            bx,
            real_body: bx,
            num_blobs: 1,
            max_gap: 0,
            fin: false,
            alignment: Alignment::Unknown,
            merge_to_prev: false,
            delete_flag: false,
        }
    }
    fn merge(&mut self, next: &FPChar) {
        let gap = self.real_body.x_gap(&next.real_body);
        if gap > self.max_gap {
            self.max_gap = gap;
        }
        self.bx.add(&next.bx);
        self.real_body.add(&next.real_body);
        self.num_blobs += next.num_blobs;
    }
}

/// `TBOX(TDimension, ...)` from floating point (implicit float -> int16)
fn tbox_f(l: f64, b: i32, r: f64, t: i32) -> TBox {
    TBox::new(l as i32 as i16 as i32, b, r as i32 as i16 as i32, t)
}
/// `FPRow::Pass2Analyze` `ibody` (5.5.4 `ToTDimension`): x clamped to the int16 range before truncation
/// (5.5.3: implicit float -> int16 conversion, wrapping on arm64). Identical for in-range values.
fn tbox_f_clamped(l: f64, b: i32, r: f64, t: i32) -> TBox {
    let c = |v: f64| v.clamp(i16::MIN as f64, i16::MAX as f64) as i16 as i32;
    TBox::new(c(l), b, c(r), t)
}

fn x_overlap_fraction(b1: &TBox, b2: &TBox) -> f32 {
    let m = b1.width().min(b2.width());
    if m == 0 {
        return 0.0;
    }
    -b1.x_gap(b2) as f32 / m as f32
}
fn mostly_overlap(b1: &TBox, b2: &TBox) -> bool {
    x_overlap_fraction(b1, b2) as f64 > 0.9
}
fn significant_overlap(b1: &TBox, b2: &TBox) -> bool {
    if b1.width().min(b2.width()) == 0 {
        return false;
    }
    let overlap = -b1.x_gap(b2);
    overlap > 1 || x_overlap_fraction(b1, b2) as f64 > 0.1
}
fn box_pitch(r: &TBox, b: &TBox) -> f32 {
    ((r.l + r.r - b.l - b.r).abs() as f64 / 2.0) as f32
}
fn is_good_pitch(pitch: f32, b1: &TBox, b2: &TBox) -> bool {
    let lim = pitch as f64 * (1.0 + K_FP_TOLERANCE as f64);
    if b1.width() as f64 >= lim
        || b2.width() as f64 >= lim
        || b1.height() as f64 >= lim
        || b2.height() as f64 >= lim
    {
        return false;
    }
    let real_pitch = box_pitch(b1, b2);
    // textord_space_size_is_variable = false
    (real_pitch - pitch).abs() < pitch * K_FP_TOLERANCE
}

/// `FPRow`
#[derive(Default)]
struct FPRow {
    pitch: f32,
    estimated_pitch: f32,
    height: f32,
    gap: f32,
    all_pitches: SimpleStats,
    all_gaps: SimpleStats,
    good_pitches: SimpleStats,
    good_gaps: SimpleStats,
    heights: SimpleStats,
    chars: Vec<FPChar>,
    /// TO_ROW
    real_row: u32,
}

impl FPRow {
    /// `FPRow::Init`
    fn init(h: &mut Heap, row: u32) -> FPRow {
        assert!(h.rows[row as usize].xheight > 0.0);
        let mut r = FPRow {
            real_row: row,
            ..Default::default()
        };
        h.rows[row as usize].pitch_decision = PitchType::CorrProp;
        for b in h.bbl.ids(h.rows[row as usize].blobs) {
            let bb = &h.bb[b as usize];
            if !bb.joined && bb.flow != FlowType::Leader {
                let c = FPChar::new(bb.bx);
                if !r.chars.is_empty() && significant_overlap(&c.bx, &r.chars[r.chars.len() - 1].bx)
                {
                    r.chars.last_mut().unwrap().merge(&c);
                } else {
                    r.chars.push(c);
                }
                let bound = bb.bx;
                if bound.height() as f64 * 3.0 > bound.width() as f64 {
                    r.heights.add(bound.height() as f32);
                }
            }
        }
        r.heights.finish();
        r.height = r.heights.ile(0.875);
        r
    }

    fn good_pitches(&self) -> i32 {
        self.good_pitches.size()
    }
    fn height_pitch_ratio(&mut self) -> f32 {
        if self.good_pitches.size() < 2 {
            return -1.0;
        }
        self.height / self.good_pitches.median()
    }
    fn num_chars(&self) -> usize {
        self.chars.len()
    }
    fn bx(&self, i: usize) -> TBox {
        self.chars[i].bx
    }
    fn real_body(&self, i: usize) -> TBox {
        self.chars[i].real_body
    }
    fn is_box_modified(&self, i: usize) -> bool {
        self.chars[i].bx != self.chars[i].real_body
    }
    fn center_x(&self, i: usize) -> f32 {
        ((self.chars[i].bx.l + self.chars[i].bx.r) as f64 / 2.0) as f32
    }
    fn is_final(&self, i: usize) -> bool {
        self.chars[i].fin
    }
    fn finalize(&mut self, i: usize) {
        self.chars[i].fin = true;
    }
    fn is_good(&self, i: usize) -> bool {
        self.chars[i].alignment == Alignment::Good
    }
    fn mark_good(&mut self, i: usize) {
        self.chars[i].alignment = Alignment::Good;
    }
    fn mark_bad(&mut self, i: usize) {
        self.chars[i].alignment = Alignment::Bad;
    }

    fn delete_chars(&mut self) {
        self.chars.retain(|c| !c.delete_flag);
    }

    /// `FPRow::OutputEstimations`
    fn output_estimations(&mut self, h: &mut Heap) {
        let rr = self.real_row as usize;
        if self.good_pitches.empty() {
            self.pitch = 0.0;
            h.rows[rr].pitch_decision = PitchType::CorrProp;
            return;
        }
        self.pitch = self.good_pitches.median();
        let pitch = self.pitch;
        let kern = self
            .good_gaps
            .ile(0.125)
            .min((pitch - self.height).max(0.0));
        let gmin = self.good_gaps.minimum();
        let g875 = self.good_gaps.ile(0.875);
        let (ngood, nall) = (self.good_pitches.size(), self.all_pitches.size());
        let row = &mut h.rows[rr];
        row.fixed_pitch = pitch;
        row.kern_size = kern;
        row.pr_nonsp = kern;
        row.body_size = pitch - kern;
        if (ngood as f32) < nall as f32 * K_FIXED_PITCH_THRESHOLD {
            row.pitch_decision = PitchType::CorrProp;
            return;
        } else if ngood as f64 > nall as f64 * 0.75 {
            row.pitch_decision = PitchType::DefFixed;
        } else {
            row.pitch_decision = PitchType::CorrFixed;
        }
        row.space_size = pitch;
        row.pr_space = pitch;
        row.min_space = ((pitch + gmin) as f64 * 0.5) as i32;
        // clang: fmadd
        let a = (pitch as f64).fma_c(0.25, gmin as f64);
        let b = g875 as f64;
        row.max_nonspace = (if a < b { b } else { a }) as i32;
        let space_threshold = ((row.max_nonspace + row.min_space) / 2).min(row.xheight as i32);
        for c in &self.chars {
            if c.max_gap > row.max_nonspace {
                row.max_nonspace = c.max_gap;
            }
        }
        row.space_threshold = ((row.max_nonspace + row.min_space) / 2).min(row.xheight as i32);
        row.used_dm_model = false;
        let cell = |x: i32| ICoord::new(x as i16 as i32, 0);
        let mut cells = vec![cell(self.real_body(0).l)];
        let mut right = self.real_body(0).r;
        for i in 1..self.num_chars() {
            if (self.is_final(i - 1) || self.is_final(i))
                && self.real_body(i - 1).x_gap(&self.real_body(i)) > space_threshold
            {
                cells.push(cell(right + 1));
                while (right as f32 + pitch) < self.bx(i).l as f32 {
                    right = (right as f32 + pitch) as i32;
                    cells.push(cell(right + 1));
                }
                right = self.bx(i).l;
            }
            cells.push(cell((right + self.real_body(i).l) / 2));
            right = self.real_body(i).r;
        }
        cells.push(cell(right + 1));
        h.rows[rr].char_cells.extend(cells);
    }

    /// `FPRow::EstimatePitch`
    fn estimate_pitch(&mut self, pass1: bool) {
        self.good_pitches.clear();
        self.all_pitches.clear();
        self.good_gaps.clear();
        self.all_gaps.clear();
        self.heights.clear();
        if self.num_chars() == 0 {
            return;
        }
        let mut prev_was_good = self.is_good(0);
        let mut cx0 = self.center_x(0) as i32;
        self.heights.add(self.bx(0).height() as f32);
        for i in 1..self.num_chars() {
            let cx1 = self.center_x(i) as i32;
            let pitch = cx1 - cx0;
            let gap = 0.max(self.real_body(i - 1).x_gap(&self.real_body(i)));
            self.heights.add(self.bx(i).height() as f32);
            if pitch as f64 > self.height as f64 * 0.5 {
                self.all_pitches.add(pitch as f32);
                self.all_gaps.add(gap as f32);
                if self.is_good(i) {
                    if pass1
                        || (prev_was_good
                            && (self.estimated_pitch - pitch as f32).abs()
                                < K_FP_TOLERANCE * self.estimated_pitch)
                    {
                        self.good_pitches.add(pitch as f32);
                        if !self.is_box_modified(i - 1) && !self.is_box_modified(i) {
                            self.good_gaps.add(gap as f32);
                        }
                    }
                    prev_was_good = true;
                } else {
                    prev_was_good = false;
                }
            }
            cx0 = cx1;
        }
        self.good_pitches.finish();
        self.all_pitches.finish();
        self.good_gaps.finish();
        self.all_gaps.finish();
        self.heights.finish();
        self.height = self.heights.ile(0.875);
        if self.all_pitches.empty() {
            self.pitch = 0.0;
            self.gap = 0.0;
        } else if self.good_pitches.size() < 2 {
            self.pitch = self.all_pitches.median();
            assert!(self.pitch > 0.0);
            self.gap = self.all_gaps.ile(0.125);
        } else {
            self.pitch = self.good_pitches.median();
            assert!(self.pitch > 0.0);
            self.gap = self.good_gaps.ile(0.125);
        }
    }

    /// `FPRow::Pass1Analyze`
    fn pass1_analyze(&mut self) {
        let n = self.num_chars();
        if n < 2 {
            return;
        }
        if self.estimated_pitch > 0.0 {
            for i in 2..n {
                if is_good_pitch(self.estimated_pitch, &self.bx(i - 2), &self.bx(i - 1))
                    && is_good_pitch(self.estimated_pitch, &self.bx(i - 1), &self.bx(i))
                {
                    self.mark_good(i - 1);
                }
            }
        } else {
            for i in 2..n {
                if is_good_pitch(
                    box_pitch(&self.bx(i - 2), &self.bx(i - 1)),
                    &self.bx(i - 1),
                    &self.bx(i),
                ) {
                    self.mark_good(i - 1);
                }
            }
        }
        self.chars[0].alignment = self.chars[1].alignment;
        self.chars[n - 1].alignment = self.chars[n - 2].alignment;
    }

    /// `FPRow::Pass2Analyze`
    fn pass2_analyze(&mut self) -> bool {
        let mut changed = false;
        let n = self.num_chars();
        if n <= 1 || self.estimated_pitch == 0.0 {
            return false;
        }
        let est = self.estimated_pitch;
        let tol_h = est * (1.0 + K_FP_TOLERANCE);
        for i in 0..n {
            if self.is_final(i) {
                continue;
            }
            let alignment = self.chars[i].alignment;
            let mut intersecting = false;
            let mut not_intersecting = false;
            if i < n - 1 && self.is_final(i + 1) {
                let mut skipped_whitespaces = false;
                // clang: fmadd (center_x + -1.5 * est)
                let mut c1 = (est as f64).fma_c(-1.5, self.center_x(i + 1) as f64) as f32;
                while c1 > self.bx(i).r as f32 {
                    skipped_whitespaces = true;
                    c1 -= est;
                }
                let mut ibody =
                    tbox_f_clamped(c1 as f64, self.bx(i).b, (c1 + est) as f64, self.bx(i).t);
                let mut j = i as i64;
                let mut merged = TBox::NULL;
                while j >= 0
                    && !self.is_final(j as usize)
                    && mostly_overlap(&ibody, &self.bx(j as usize))
                    && (merged.bounding_union(&self.bx(j as usize)).height() as f32) < tol_h
                {
                    merged.add(&self.bx(j as usize));
                    j -= 1;
                }
                if j >= 0 && significant_overlap(&ibody, &self.bx(j as usize)) {
                    if !self.is_final(j as usize) {
                        intersecting = true;
                    }
                } else {
                    not_intersecting = true;
                    if i as i64 - j > 0 {
                        if i as i64 - j == 1 {
                            if !skipped_whitespaces {
                                self.mark_good(i);
                            }
                            if self.bx(i).width() as f64 <= est as f64 * 0.5 {
                                ibody.add(&self.bx(i));
                                self.chars[i].bx = ibody;
                            }
                            self.chars[i].merge_to_prev = false;
                            self.finalize(i);
                        } else {
                            let mut k = i as i64;
                            while k > j + 1 {
                                self.chars[k as usize].merge_to_prev = true;
                                k -= 1;
                            }
                        }
                    }
                }
            }
            if i > 0 && self.is_final(i - 1) {
                let mut skipped_whitespaces = false;
                let mut c1 = (est as f64).fma_c(1.5, self.center_x(i - 1) as f64) as f32;
                while c1 < self.bx(i).l as f32 {
                    skipped_whitespaces = true;
                    c1 += est;
                }
                let mut ibody =
                    tbox_f_clamped((c1 - est) as f64, self.bx(i).b, c1 as f64, self.bx(i).t);
                let mut j = i;
                let mut merged = TBox::NULL;
                while j < n
                    && !self.is_final(j)
                    && mostly_overlap(&ibody, &self.bx(j))
                    && (merged.bounding_union(&self.bx(j)).height() as f32) < tol_h
                {
                    merged.add(&self.bx(j));
                    j += 1;
                }
                if j < n && significant_overlap(&ibody, &self.bx(j)) {
                    if !self.is_final(j) {
                        intersecting = true;
                    }
                } else {
                    not_intersecting = true;
                    if j - i > 0 {
                        if j - i == 1 {
                            if !skipped_whitespaces {
                                self.mark_good(i);
                            }
                            if self.bx(i).width() as f64 <= est as f64 * 0.5 {
                                ibody.add(&self.bx(i));
                                self.chars[i].bx = ibody;
                            }
                            self.chars[i].merge_to_prev = false;
                            self.finalize(i);
                        } else {
                            for k in i + 1..j {
                                self.chars[k].merge_to_prev = true;
                            }
                        }
                    }
                }
            }
            if intersecting && !not_intersecting {
                self.mark_bad(i);
            }
            if self.chars[i].alignment != alignment || self.chars[i].merge_to_prev {
                changed = true;
            }
        }
        changed
    }

    /// `FPRow::MergeFragments`
    fn merge_fragments(&mut self) {
        let mut last_char = 0usize;
        for j in 0..self.num_chars() {
            if self.chars[j].merge_to_prev {
                let c = self.chars[j];
                self.chars[last_char].merge(&c);
                self.chars[j].delete_flag = true;
                self.chars[last_char].alignment = Alignment::Unknown;
                self.chars[j - 1].merge_to_prev = false;
            } else {
                last_char = j;
            }
        }
        self.delete_chars();
    }

    /// `FPRow::FinalizeLargeChars`
    fn finalize_large_chars(&mut self) {
        let row_pitch = self.estimated_pitch;
        let n = self.num_chars();
        for i in 0..n {
            if self.is_final(i) {
                continue;
            }
            if i > 0 && self.is_final(i - 1) && i < n - 1 && self.is_final(i + 1) {
                self.finalize(i);
                continue;
            }
            let cx = self.center_x(i) as f64;
            // clang: fmadd (row_pitch * -0.5 + cx, row_pitch * 0.5 + cx)
            let ibody = tbox_f(
                (row_pitch as f64).fma_c(-0.5, cx),
                0,
                (row_pitch as f64).fma_c(0.5, cx),
                1,
            );
            if i > 0 {
                if x_overlap_fraction(&ibody, &self.bx(i - 1)) as f64 > 0.1 {
                    continue;
                }
                if !self.is_final(i - 1)
                    && (self.bx(i).union(&self.bx(i - 1)).width() as f32) < row_pitch
                {
                    continue;
                }
            }
            if i < n - 1 {
                if x_overlap_fraction(&ibody, &self.bx(i + 1)) as f64 > 0.1 {
                    continue;
                }
                if !self.is_final(i + 1)
                    && (self.bx(i).union(&self.bx(i + 1)).width() as f32) < row_pitch
                {
                    continue;
                }
            }
            self.finalize(i);
        }
        for i in 0..n {
            if !self.is_final(i) {
                continue;
            }
            let (mut good_pitch, mut bad_pitch) = (false, false);
            if i > 0 && self.is_final(i - 1) {
                if is_good_pitch(row_pitch, &self.bx(i - 1), &self.bx(i)) {
                    good_pitch = true;
                } else {
                    bad_pitch = true;
                }
            }
            if i < n - 1 && self.is_final(i + 1) {
                if is_good_pitch(row_pitch, &self.bx(i), &self.bx(i + 1)) {
                    good_pitch = true;
                } else {
                    bad_pitch = true;
                }
            }
            if good_pitch && !bad_pitch {
                self.mark_good(i);
            } else if !good_pitch && bad_pitch {
                self.mark_bad(i);
            }
        }
    }
}

/// `FPAnalyzer`
struct FPAnalyzer {
    rows: Vec<FPRow>,
    num_tall_rows: usize,
    num_bad_rows: usize,
    max_chars_per_row: usize,
}

impl FPAnalyzer {
    fn new(h: &mut Heap, tbs: &[u32]) -> FPAnalyzer {
        for &tb in tbs {
            if !h.rowl.empty(h.to_blocks[tb as usize].rows) {
                assert!(h.to_blocks[tb as usize].xheight > 0.0);
                super::topitch::find_repeated_chars(h, tb);
            }
        }
        let mut a = FPAnalyzer {
            rows: Vec::new(),
            num_tall_rows: 0,
            num_bad_rows: 0,
            max_chars_per_row: 0,
        };
        for &tb in tbs {
            let rl = h.to_blocks[tb as usize].rows;
            let mut it = EIt::new(&h.rowl, rl);
            it.mark_cycle_pt();
            while !it.cycled_list(&h.rowl) {
                let r = FPRow::init(h, it.data());
                a.max_chars_per_row = a.max_chars_per_row.max(r.num_chars());
                a.rows.push(r);
                it.forward(&h.rowl);
            }
        }
        a
    }

    fn pass1_analyze(&mut self) {
        for r in &mut self.rows {
            r.pass1_analyze();
        }
    }

    fn maybe_fixed_pitch(&self) -> bool {
        !(self.rows.is_empty() || self.rows.len() <= self.num_bad_rows + self.num_tall_rows + 1)
    }

    /// `FPAnalyzer::EstimatePitch`
    fn estimate_pitch(&mut self, pass1: bool) {
        let mut stats = LocalCorrelation::default();
        self.num_tall_rows = 0;
        self.num_bad_rows = 0;
        for r in &mut self.rows {
            r.estimate_pitch(pass1);
            if r.good_pitches() != 0 {
                stats.add(r.height + r.gap, r.pitch, r.good_pitches());
                if r.height_pitch_ratio() as f64 > 1.1 {
                    self.num_tall_rows += 1;
                }
            } else {
                self.num_bad_rows += 1;
            }
        }
        stats.finish();
        for r in &mut self.rows {
            if r.good_pitches() >= 5 {
                r.estimated_pitch = r.pitch;
            } else if r.num_chars() > 1 {
                let e = stats.estimate_y_for(r.height + r.gap, 0.1);
                if e > r.pitch || r.pitch as f64 > r.height as f64 * 2.0 {
                    r.estimated_pitch = e;
                } else {
                    r.estimated_pitch = r.pitch;
                }
            }
        }
    }
}

/// `compute_fixed_pitch_cjk`
pub fn compute_fixed_pitch_cjk(h: &mut Heap, tbs: &[u32]) {
    let mut a = FPAnalyzer::new(h, tbs);
    if a.rows.is_empty() {
        return;
    }
    a.pass1_analyze();
    a.estimate_pitch(true);
    a.pass1_analyze();
    a.estimate_pitch(true);
    if !a.maybe_fixed_pitch() {
        return;
    }
    let max_iteration = a.max_chars_per_row + 100;
    let mut iteration = 0usize;
    loop {
        for r in &mut a.rows {
            r.merge_fragments();
        }
        for r in &mut a.rows {
            r.finalize_large_chars();
        }
        a.estimate_pitch(false);
        iteration += 1;
        let mut changed = false;
        for r in &mut a.rows {
            if r.pass2_analyze() {
                changed = true;
            }
        }
        if !(changed && iteration < max_iteration) {
            break;
        }
    }
    for r in &mut a.rows {
        r.output_estimations(h);
    }
}
