// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/tospace.cpp, src/textord/gap_map.cpp
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! tospace.cpp (+ gap_map.cpp) port: word spacing thresholds in proportional lines (`to_spacing`,
//! `block_spacing_stats`, `row_spacing_stats`, `old_to_method`, `isolated_row_stats`,
//! `improve_row_threshold`) and word building (`make_prop_words`, `make_a_word_break`, `narrow_blob`,
//! `wide_blob`, `suspected_punct_blob`, `peek_at_next_gap`, `find_mean_blob_spacing`, `ignore_big_gap`,
//! `reduced_box_next`, `reduced_box_for_blob`). The parameters are Tesseract defaults (tosp_*); those the
//! language configuration can change (`tosp_old_to_method`, `tosp_old_to_constrain_sp_kn`,
//! `tosp_old_sp_kn_th_factor`, `tosp_only_small_gaps_for_kern`, `tosp_use_pre_chopping`) are read from `Heap::lp`.
#![allow(dead_code)]
#![allow(unused_assignments)]
#![allow(clippy::too_many_arguments)]

use super::blobbox::{Heap, PitchType};
use super::elist::{EIt, NIL};
use super::geom::{ICoord, Stats, TBox, int_cast_rounded_f};
use super::ocr::{W_BOL, W_EOL, W_FUZZY_NON, W_FUZZY_SP};

const MAXSPACING: i32 = 128;
const TOSP_ONLY_USE_PROP_ROWS: bool = true;
const TOSP_BLOCK_USE_CERT_SPACES: bool = true;
const TOSP_ROW_USE_CERT_SPACES: bool = true;
const TOSP_NARROW_BLOBS_NOT_CERT: bool = true;
const TOSP_ROW_USE_CERT_SPACES1: bool = true;
const TOSP_RECOVERY_ISOLATED_ROW_STATS: bool = true;
const TOSP_ALL_FLIPS_FUZZY: bool = false;
const TOSP_FUZZY_LIMIT_ALL: bool = true;
const TOSP_USE_XHT_GAPS: bool = true;
const TOSP_ONLY_USE_XHT_GAPS: bool = false;
const TOSP_RULE_9_TEST_PUNCT: bool = false;
const TOSP_FLIP_FUZZ_KN_TO_SP: bool = true;
const TOSP_FLIP_FUZZ_SP_TO_KN: bool = true;
const TOSP_IMPROVE_THRESH: bool = false;
const TOSP_ENOUGH_SPACE_SAMPLES_FOR_MEDIAN: i32 = 3;
const TOSP_REDO_KERN_LIMIT: i32 = 10;
const TOSP_FEW_SAMPLES: i32 = 40;
const TOSP_SHORT_ROW: i32 = 20;
const TOSP_SANITY_METHOD: i32 = 1;
const TOSP_NARROW_FRACTION: f64 = 0.3;
const TOSP_NARROW_ASPECT_RATIO: f64 = 0.48;
const TOSP_WIDE_FRACTION: f64 = 0.52;
const TOSP_FUZZY_SPACE_FACTOR1: f64 = 0.5;
const TOSP_FUZZY_SPACE_FACTOR2: f64 = 0.72;
const TOSP_GAP_FACTOR: f64 = 0.83;
const TOSP_KERN_GAP_FACTOR3: f64 = 2.5;
const TOSP_IGNORE_BIG_GAPS: f64 = -1.0;
const TOSP_IGNORE_VERY_BIG_GAPS: f64 = 3.5;
const TOSP_REP_SPACE: f64 = 1.6;
const TOSP_ENOUGH_SMALL_GAPS: f64 = 0.65;
const TOSP_TABLE_KN_SP_RATIO: f64 = 2.25;
const TOSP_TABLE_XHT_SP_RATIO: f64 = 0.33;
const TOSP_TABLE_FUZZY_KN_SP_RATIO: f64 = 3.0;
const TOSP_FUZZY_KN_FRACTION: f64 = 0.5;
const TOSP_FUZZY_SP_FRACTION: f64 = 0.5;
const TOSP_INIT_GUESS_KN_MULT: f64 = 2.2;
const TOSP_INIT_GUESS_XHT_MULT: f64 = 0.28;
const TOSP_MAX_SANE_KN_THRESH: f64 = 5.0;
const TOSP_FLIP_CAUTION: f64 = 0.0;
const TOSP_LARGE_KERNING: f64 = 0.19;
const TOSP_DONT_FOOL_WITH_SMALL_KERNS: f64 = -1.0;
const TOSP_NEAR_LH_EDGE: f64 = 0.0;
const TOSP_SILLY_KN_SP_GAP: f64 = 0.2;
const TOSP_PASS_WIDE_FUZZ_SP_TO_CONTEXT: f64 = 0.75;
const GAPMAP_BIG_GAPS: f64 = 1.75;

// ------------------------------------------------------------------ GAPMAP
struct GapMap {
    total_rows: i32,
    min_left: i32,
    max_right: i32,
    bucket_size: i32,
    map_max: i32,
    any_tabs: bool,
    map: Vec<i32>,
}

impl GapMap {
    fn new(h: &Heap, tb: u32) -> GapMap {
        let mut g = GapMap {
            total_rows: 0,
            min_left: i16::MAX as i32,
            max_right: -(i16::MAX as i32),
            bucket_size: 0,
            map_max: 0,
            any_tabs: false,
            map: Vec::new(),
        };
        let mut xht_stats = Stats::new(0, 127);
        let rows = h.rowl.ids(h.to_blocks[tb as usize].rows);
        for &r in &rows {
            let row = &h.rows[r as usize];
            if !h.bbl.empty(row.blobs) {
                g.total_rows += 1;
                xht_stats.add((row.xheight as f64 + 0.5).floor() as i16 as i32, 1);
                let it = EIt::new(&h.bbl, row.blobs);
                let start = h.bb[it.data() as usize].bx.l;
                let end = h.bb[it.data_relative(&h.bbl, -1) as usize].bx.r;
                if g.min_left > start {
                    g.min_left = start;
                }
                if g.max_right < end {
                    g.max_right = end;
                }
            }
        }
        if g.total_rows < 3 || g.min_left >= g.max_right {
            g.bucket_size = 0;
            g.map_max = 0;
            g.total_rows = 0;
            g.min_left = 0;
            g.max_right = 0;
            return g;
        }
        g.bucket_size = ((xht_stats.median() + 0.5).floor() as i16 as i32) / 2;
        g.map_max = (g.max_right - g.min_left) / g.bucket_size;
        g.map = vec![0; (g.map_max + 1) as usize];
        for &r in &rows {
            let row = &h.rows[r as usize];
            if h.bbl.empty(row.blobs) {
                continue;
            }
            let mut it = EIt::new(&h.bbl, row.blobs);
            it.mark_cycle_pt();
            let mut prev = h.box_next(&mut it);
            while !it.cycled_list(&h.bbl) {
                let bb = h.box_next(&mut it);
                let gap_width = (bb.l - prev.r) as i16 as i32;
                if gap_width as f64 > GAPMAP_BIG_GAPS * row.xheight as f64 && gap_width > 2 {
                    let min_q = (prev.r - g.min_left) / g.bucket_size;
                    let mut max_q = (bb.l - g.min_left) / g.bucket_size;
                    if max_q > g.map_max {
                        max_q = g.map_max;
                    }
                    for i in min_q..=max_q {
                        g.map[i as usize] += 1;
                    }
                }
                prev = bb;
            }
        }
        for i in 0..=g.map_max {
            if g.map[i as usize] > g.total_rows / 2 {
                g.any_tabs = true;
            }
        }
        g
    }

    fn table_gap(&self, left: i32, right: i32) -> bool {
        if !self.any_tabs {
            return false;
        }
        let mut min_q = ((left - self.min_left) / self.bucket_size) as i16 as i32;
        let mut max_q = ((right - self.min_left) / self.bucket_size) as i16 as i32;
        if min_q < 0 {
            min_q = 0;
        }
        if max_q > self.map_max {
            max_q = self.map_max;
        }
        (min_q..=max_q).any(|i| self.map[i as usize] > self.total_rows / 2)
    }
}

// ------------------------------------------------------------------ helpers
fn narrow_blob(xh: f32, b: &TBox) -> bool {
    b.width() as f64 <= TOSP_NARROW_FRACTION * xh as f64
        || ((b.width() as f32 / b.height() as f32) as f64) <= TOSP_NARROW_ASPECT_RATIO
}
fn wide_blob(xh: f32, b: &TBox) -> bool {
    b.width() as f64 >= TOSP_WIDE_FRACTION * xh as f64
}

fn suspected_punct_blob(h: &Heap, row: u32, b: &TBox) -> bool {
    let r = &h.rows[row as usize];
    let centre = ((b.r + b.l) as f64 / 2.0) as f32;
    let baseline = r.baseline.y(centre as f64) as f32;
    b.height() as f64 <= 0.66 * r.xheight as f64
        || (b.t as f64) < (baseline as f64 + r.xheight as f64 / 2.0)
        || (b.b as f64) > (baseline as f64 + r.xheight as f64 / 2.0)
}

fn ignore_big_gap(h: &Heap, row: u32, gapmap: &GapMap, left: i32, right: i32) -> bool {
    let xh = h.rows[row as usize].xheight as f64;
    let gap = (right - left + 1) as i16 as i32;
    let _ = TOSP_IGNORE_BIG_GAPS; // -1: only very big gaps and table gaps
    if gap as f64 > TOSP_IGNORE_VERY_BIG_GAPS * xh {
        return true;
    }
    (gap as f64 > GAPMAP_BIG_GAPS * xh) && gapmap.table_gap(left, right)
}

thread_local! {
    /// `reduced_box_for_blob` results precomputed (in parallel) for the blobs of the rows of `to_spacing`,
    /// by blob id; valid during `to_spacing` (the rows' baselines/x-heights and the blobs do not change there).
    static REDUCED: std::cell::RefCell<Vec<Option<(TBox, i32)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `reduced_box_for_blob`: (box, left_above_xht)
fn reduced_box_for_blob(h: &Heap, blob: u32, row: u32) -> (TBox, i32) {
    if let Some(v) = REDUCED.with(|c| c.borrow().get(blob as usize).copied().flatten()) {
        return v;
    }
    reduced_box_for_blob_calc(h, blob, row)
}

fn reduced_box_for_blob_calc(h: &Heap, blob: u32, row: u32) -> (TBox, i32) {
    let r = &h.rows[row as usize];
    let bb = h.bb[blob as usize].bx;
    let cb = h.bb[blob as usize].cblob;
    let centre = ((bb.l + bb.r) as f64 / 2.0) as f32;
    let baseline = r.baseline.y(centre as f64) as f32;
    let (l1, j1) = h.find_cblob_hlimits(
        cb,
        (baseline as f64 + 1.1 * r.xheight as f64) as f32,
        i16::MAX as f32,
    );
    let left_above_xht = if l1 > j1 {
        i16::MAX as i32
    } else {
        l1.floor() as i16 as i32
    };
    let (left_limit, junk) = h.find_cblob_hlimits(cb, baseline, i16::MAX as f32);
    if left_limit > junk {
        return (TBox::NULL, left_above_xht);
    }
    let (junk, right_limit) = h.find_cblob_hlimits(cb, -(i16::MAX as f32), baseline + r.xheight);
    if junk > right_limit {
        return (TBox::NULL, left_above_xht);
    }
    (
        TBox::from_pts(
            ICoord::new(left_limit.floor() as i16 as i32, bb.b),
            ICoord::new(right_limit.ceil() as i16 as i32, bb.t),
        ),
        left_above_xht,
    )
}

/// `reduced_box_next`
fn reduced_box_next(h: &mut Heap, row: u32, it: &mut EIt) -> TBox {
    let mut blob = it.data();
    if h.bb[blob as usize].reduced {
        let rb = h.bb[blob as usize].red_box;
        loop {
            it.forward(&h.bbl);
            blob = it.data();
            if !(h.bb[blob as usize].cblob == NIL || h.bb[blob as usize].joined) {
                break;
            }
        }
        return rb;
    }
    let head = blob;
    let mut full_box = h.bb[blob as usize].bx;
    let (mut reduced, mut left_above_xht) = reduced_box_for_blob(h, blob, row);
    loop {
        it.forward(&h.bbl);
        blob = it.data();
        if h.bb[blob as usize].cblob == NIL {
            full_box.add(&h.bb[blob as usize].bx);
        } else if h.bb[blob as usize].joined {
            let (rb, nl) = reduced_box_for_blob(h, blob, row);
            reduced.add(&rb);
            left_above_xht = left_above_xht.min(nl);
        }
        if !(h.bb[blob as usize].cblob == NIL || h.bb[blob as usize].joined) {
            break;
        }
    }
    let xh = h.rows[row as usize].xheight;
    if !(reduced.width() > 0
        && (reduced.l as f64 + TOSP_NEAR_LH_EDGE * reduced.width() as f64) < left_above_xht as f64
        && reduced.height() as f64 > 0.7 * xh as f64)
    {
        reduced = full_box;
    }
    h.bb[head as usize].red_box = reduced;
    h.bb[head as usize].reduced = true;
    reduced
}

/// Statistics box: `box_next_pre_chopped` if `tosp_use_pre_chopping`, otherwise (tosp_stats_use_xht_gaps)
/// `reduced_box_next`
fn stats_box_next(h: &mut Heap, row: u32, it: &mut EIt) -> TBox {
    if h.lp.tosp_use_pre_chopping {
        h.box_next_pre_chopped(it)
    } else {
        reduced_box_next(h, row, it)
    }
}

fn stats_count_under(stats: &Stats, threshold: i32) -> i32 {
    let mut total: i32 = 0;
    for i in 0..threshold as i16 as i32 {
        total = (total + stats.pile_count(i)) as i16 as i32;
    }
    total
}

// ------------------------------------------------------------------ to_spacing
/// `Textord::to_spacing`
pub fn to_spacing(h: &mut Heap, tbs: &[u32]) {
    // reduced boxes of all blobs with outlines in the blocks' rows, computed up front in parallel
    let mut todo: Vec<(u32, u32)> = Vec::new();
    for &tb in tbs {
        for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
            todo.extend(
                h.bbl
                    .ids(h.rows[r as usize].blobs)
                    .into_iter()
                    .filter(|&b| h.bb[b as usize].cblob != NIL)
                    .map(|b| (b, r)),
            );
        }
    }
    let hr: &Heap = h;
    let boxes = super::par::map(&todo, 64, |&(b, r)| reduced_box_for_blob_calc(hr, b, r));
    REDUCED.with(|c| {
        let mut c = c.borrow_mut();
        c.clear();
        c.resize(h.bb.len(), None);
        for (&(b, _), v) in todo.iter().zip(boxes) {
            c[b as usize] = Some(v);
        }
    });
    to_spacing_blocks(h, tbs);
    REDUCED.with(|c| *c.borrow_mut() = Vec::new());
}

fn to_spacing_blocks(h: &mut Heap, tbs: &[u32]) {
    for &tb in tbs {
        let gapmap = GapMap::new(h, tb);
        let (bsp, mut bnon) = block_spacing_stats(h, tb, &gapmap);
        if h.lp.tosp_old_to_method && h.lp.tosp_old_to_constrain_sp_kn && bnon > bsp / 3 {
            bnon = bsp / 3;
        }
        for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
            let pd = h.rows[r as usize].pitch_decision;
            if pd == PitchType::DefProp || pd == PitchType::CorrProp {
                row_spacing_stats(h, r, &gapmap, bsp, bnon);
            }
        }
    }
}

fn prop_row(h: &Heap, r: u32) -> bool {
    let pd = h.rows[r as usize].pitch_decision;
    !TOSP_ONLY_USE_PROP_ROWS || pd == PitchType::DefProp || pd == PitchType::CorrProp
}

/// `block_spacing_stats`: (block_space_gap_width, block_non_space_gap_width)
fn block_spacing_stats(h: &mut Heap, tb: u32, gapmap: &GapMap) -> (i32, i32) {
    let mut all_gap_stats = Stats::new(0, MAXSPACING - 1);
    let mut space_gap_stats = Stats::new(0, MAXSPACING - 1);
    let mut minwidth: i32 = MAXSPACING;
    let rows = h.rowl.ids(h.to_blocks[tb as usize].rows);
    for &r in &rows {
        let bl = h.rows[r as usize].blobs;
        if h.bbl.empty(bl) || !prop_row(h, r) {
            continue;
        }
        let mut it = EIt::new(&h.bbl, bl);
        it.mark_cycle_pt();
        let mut bb = stats_box_next(h, r, &mut it);
        if bb.width() < minwidth {
            minwidth = bb.width();
        }
        let mut prev = bb;
        while !it.cycled_list(&h.bbl) {
            bb = stats_box_next(h, r, &mut it);
            if bb.width() < minwidth {
                minwidth = bb.width();
            }
            let (left, right) = (prev.r as i16 as i32, bb.l as i16 as i32);
            let gap_width = (right - left) as i16 as i32;
            if !ignore_big_gap(h, r, gapmap, left, right) {
                all_gap_stats.add(gap_width, 1);
            }
            prev = bb;
        }
    }
    if all_gap_stats.get_total() <= 1 {
        return (-1, minwidth);
    }
    let bnon = all_gap_stats.median().floor() as i16 as i32;
    for &r in &rows {
        let bl = h.rows[r as usize].blobs;
        if h.bbl.empty(bl) || !prop_row(h, r) {
            continue;
        }
        let xh = h.rows[r as usize].xheight;
        let real_space_threshold = ((TOSP_INIT_GUESS_KN_MULT * bnon as f64) as f32)
            .max((TOSP_INIT_GUESS_XHT_MULT * xh as f64) as f32);
        let mut it = EIt::new(&h.bbl, bl);
        it.mark_cycle_pt();
        let mut prev = stats_box_next(h, r, &mut it);
        while !it.cycled_list(&h.bbl) {
            let bb = stats_box_next(h, r, &mut it);
            let (left, right) = (prev.r as i16 as i32, bb.l as i16 as i32);
            let gap_width = (right - left) as i16 as i32;
            if gap_width as f32 > real_space_threshold && !ignore_big_gap(h, r, gapmap, left, right)
            {
                let g = gap_width as f64;
                let xhd = xh as f64;
                if !TOSP_BLOCK_USE_CERT_SPACES
                    || g > TOSP_FUZZY_SPACE_FACTOR2 * xhd
                    || (g > TOSP_FUZZY_SPACE_FACTOR1 * xhd
                        && (!TOSP_NARROW_BLOBS_NOT_CERT
                            || (!narrow_blob(xh, &prev) && !narrow_blob(xh, &bb))))
                    || (wide_blob(xh, &prev) && wide_blob(xh, &bb))
                {
                    space_gap_stats.add(gap_width, 1);
                }
            }
            prev = bb;
        }
    }
    let bsp = if space_gap_stats.get_total() <= 2 {
        -1
    } else {
        (space_gap_stats.median().floor() as i16 as i32).max((3 * bnon) as i16 as i32)
    };
    (bsp, bnon)
}

/// `row_spacing_stats`
fn row_spacing_stats(
    h: &mut Heap,
    row: u32,
    gapmap: &GapMap,
    mut block_space_gap_width: i32,
    block_non_space_gap_width: i32,
) {
    let mut all_gap_stats = Stats::new(0, MAXSPACING - 1);
    let mut cert_space_gap_stats = Stats::new(0, MAXSPACING - 1);
    let mut all_space_gap_stats = Stats::new(0, MAXSPACING - 1);
    let mut small_gap_stats = Stats::new(0, MAXSPACING - 1);
    let mut large_gap_count = 0i32;
    let good_block_space_estimate = block_space_gap_width > 0;
    let xh = h.rows[row as usize].xheight;
    if !good_block_space_estimate {
        block_space_gap_width = (xh / 2.0).floor() as i16 as i32;
    }
    let bl = h.rows[row as usize].blobs;
    if !h.bbl.empty(bl) {
        // tosp_threshold_bias1 == 0: old method
        let real_space_threshold =
            ((block_space_gap_width + block_non_space_gap_width) / 2) as i16 as i32;
        let mut it = EIt::new(&h.bbl, bl);
        it.mark_cycle_pt();
        let mut prev = stats_box_next(h, row, &mut it);
        while !it.cycled_list(&h.bbl) {
            let bb = stats_box_next(h, row, &mut it);
            let (left, right) = (prev.r as i16 as i32, bb.l as i16 as i32);
            let gap_width = (right - left) as i16 as i32;
            if ignore_big_gap(h, row, gapmap, left, right) {
                large_gap_count += 1;
            } else {
                if gap_width >= real_space_threshold {
                    let g = gap_width as f64;
                    let xhd = xh as f64;
                    if !TOSP_ROW_USE_CERT_SPACES
                        || g > TOSP_FUZZY_SPACE_FACTOR2 * xhd
                        || (g > TOSP_FUZZY_SPACE_FACTOR1 * xhd
                            && (!TOSP_NARROW_BLOBS_NOT_CERT
                                || (!narrow_blob(xh, &prev) && !narrow_blob(xh, &bb))))
                        || (wide_blob(xh, &prev) && wide_blob(xh, &bb))
                    {
                        cert_space_gap_stats.add(gap_width, 1);
                    }
                    all_space_gap_stats.add(gap_width, 1);
                } else {
                    small_gap_stats.add(gap_width, 1);
                }
                all_gap_stats.add(gap_width, 1);
            }
            prev = bb;
        }
    }
    let h_factor = h.lp.tosp_old_sp_kn_th_factor;
    let old_to = h.lp.tosp_old_to_method;
    let suspected_table = large_gap_count > 1
        || (large_gap_count > 0 && all_gap_stats.get_total() <= TOSP_FEW_SAMPLES);
    if cert_space_gap_stats.get_total() >= TOSP_ENOUGH_SPACE_SAMPLES_FOR_MEDIAN
        || ((suspected_table || all_gap_stats.get_total() <= TOSP_SHORT_ROW)
            && cert_space_gap_stats.get_total() > 0)
    {
        old_to_method(
            h,
            row,
            &all_gap_stats,
            &cert_space_gap_stats,
            &small_gap_stats,
            block_space_gap_width,
            block_non_space_gap_width,
        );
    } else if !TOSP_RECOVERY_ISOLATED_ROW_STATS
        || !isolated_row_stats(h, row, gapmap, &all_gap_stats, suspected_table)
    {
        if TOSP_ROW_USE_CERT_SPACES1 && good_block_space_estimate {
            let r = &mut h.rows[row as usize];
            r.space_size = block_space_gap_width as f32;
            if all_gap_stats.get_total() > TOSP_REDO_KERN_LIMIT {
                r.kern_size = all_gap_stats.median() as f32;
            } else {
                r.kern_size = block_non_space_gap_width as f32;
            }
            r.space_threshold = (((r.space_size + r.kern_size) as f64 / h_factor).floor()) as i32;
        } else {
            old_to_method(
                h,
                row,
                &all_gap_stats,
                &all_space_gap_stats,
                &small_gap_stats,
                block_space_gap_width,
                block_non_space_gap_width,
            );
        }
    }
    if TOSP_IMPROVE_THRESH && !suspected_table {
        // improve_row_threshold (off by default)
    }
    let r = &mut h.rows[row as usize];
    // tosp_sanity_method == 1
    let _ = TOSP_SANITY_METHOD;
    let mut sane_space;
    let sane_threshold;
    if (r.space_size as f64) < h.lp.tosp_min_sane_kn_sp * r.kern_size.max(2.5) as f64
        || ((r.space_size - r.kern_size) as f64) < TOSP_SILLY_KN_SP_GAP * r.xheight as f64
    {
        if good_block_space_estimate
            && block_space_gap_width as f64 >= h.lp.tosp_min_sane_kn_sp * r.kern_size as f64
        {
            sane_space = block_space_gap_width as f32;
        } else {
            sane_space =
                ((h.lp.tosp_min_sane_kn_sp as f32) * r.kern_size.max(2.5)).max(r.xheight / 2.0);
        }
        r.space_size = sane_space;
        r.space_threshold = (((r.space_size + r.kern_size) as f64 / h_factor).floor()) as i32;
    }
    let st = (TOSP_MAX_SANE_KN_THRESH * r.kern_size.max(2.5) as f64).floor() as i32;
    if r.space_threshold > st {
        r.space_threshold = st;
        if r.space_size <= st as f32 {
            r.space_size = r.space_threshold as f32 + 1.0;
        }
    }
    if suspected_table {
        sane_space = ((TOSP_TABLE_KN_SP_RATIO * r.kern_size as f64) as f32)
            .max((TOSP_TABLE_XHT_SP_RATIO * r.xheight as f64) as f32);
        sane_threshold = ((sane_space + r.kern_size) / 2.0).floor() as i32;
        if r.space_size < sane_space || r.space_threshold < sane_threshold {
            r.space_threshold = sane_space as i32;
            r.space_size = (r.space_threshold as f32 + 1.0).max(r.xheight);
        }
    }
    if old_to {
        // old textord: space = above threshold (no fuzzy space)
        r.max_nonspace = r.space_threshold;
        r.min_space = r.space_threshold + 1;
    } else {
        r.min_space = ((h.lp.tosp_fuzzy_space_factor * r.xheight as f64).ceil() as i32)
            .min(r.space_size as i32);
        if r.min_space <= r.space_threshold {
            r.min_space = r.space_threshold + 1;
        }
        let max_max_nonspace = ((r.space_threshold as f32 + r.kern_size) / 2.0) as i32;
        r.max_nonspace = max_max_nonspace;
        let mut max: i32 = 0;
        for index in 0..=max_max_nonspace {
            if all_gap_stats.pile_count(index) > max {
                max = all_gap_stats.pile_count(index) as i16 as i32;
            }
            if index as f32 > r.kern_size
                && (all_gap_stats.pile_count(index) as f64) < 0.1 * max as f64
            {
                r.max_nonspace = index;
                break;
            }
        }
    }
    if TOSP_FUZZY_SP_FRACTION > 0.0 && r.space_size > r.space_threshold as f32 {
        r.min_space = r.min_space.max(
            (r.space_threshold as f64
                + TOSP_FUZZY_SP_FRACTION * (r.space_size - r.space_threshold as f32) as f64)
                .ceil() as i32,
        );
    }
    if TOSP_TABLE_FUZZY_KN_SP_RATIO > 0.0 && (suspected_table || TOSP_FUZZY_LIMIT_ALL) {
        r.min_space = r
            .min_space
            .max((TOSP_TABLE_FUZZY_KN_SP_RATIO * r.kern_size as f64).ceil() as i32);
    }
    if TOSP_FUZZY_KN_FRACTION > 0.0 && r.kern_size < r.space_threshold as f32 {
        r.max_nonspace = (0.5
            + r.kern_size as f64
            + TOSP_FUZZY_KN_FRACTION * (r.space_threshold as f32 - r.kern_size) as f64)
            .floor() as i32;
    }
    if r.max_nonspace > r.space_threshold {
        r.max_nonspace = r.space_threshold;
    }
}

/// `Textord::old_to_method`
fn old_to_method(
    h: &mut Heap,
    row: u32,
    all: &Stats,
    space: &Stats,
    small: &Stats,
    bsp: i32,
    bnon: i32,
) {
    let lp = h.lp.clone();
    let r = &mut h.rows[row as usize];
    if space.get_total() >= TOSP_ENOUGH_SPACE_SAMPLES_FOR_MEDIAN {
        r.space_size = space.median() as f32;
        if r.space_size as f64 > bsp as f64 * 1.5 {
            r.space_size = bsp as f32; // tosp_old_to_bug_fix false
        }
        if r.space_size < ((bnon * 2) + 1) as f32 {
            r.space_size = ((bnon * 2) + 1) as f32;
        }
    } else if space.get_total() >= 1 {
        r.space_size = space.mean() as f32;
        if r.space_size as f64 > bsp as f64 * 1.5 {
            r.space_size = bsp as f32;
        }
        if r.space_size < ((bnon * 3) + 1) as f32 {
            r.space_size = ((bnon * 3) + 1) as f32;
        }
    } else {
        r.space_size = bsp as f32;
    }
    if lp.tosp_only_small_gaps_for_kern && small.get_total() > TOSP_REDO_KERN_LIMIT {
        r.kern_size = small.median() as f32;
    } else if all.get_total() > TOSP_REDO_KERN_LIMIT {
        r.kern_size = all.median() as f32;
    } else {
        r.kern_size = bnon as f32;
    }
    // tosp_threshold_bias2 == 0
    r.space_threshold = ((r.space_size + r.kern_size) / 2.0).floor() as i32;
    // tosp_old_to_constrain_sp_kn (tosp_sanity_method == 1)
    if lp.tosp_old_to_constrain_sp_kn
        && TOSP_SANITY_METHOD == 1
        && ((r.space_size as f64) < h.lp.tosp_min_sane_kn_sp * r.kern_size.max(2.5) as f64
            || ((r.space_size - r.kern_size) as f64) < TOSP_SILLY_KN_SP_GAP * r.xheight as f64)
    {
        if r.kern_size > 2.5 {
            r.kern_size = (r.space_size as f64 / h.lp.tosp_min_sane_kn_sp) as f32;
        }
        r.space_threshold =
            (((r.space_size + r.kern_size) as f64 / lp.tosp_old_sp_kn_th_factor).floor()) as i32;
    }
}

/// `Textord::isolated_row_stats`
fn isolated_row_stats(
    h: &mut Heap,
    row: u32,
    gapmap: &GapMap,
    all_gap_stats: &Stats,
    suspected_table: bool,
) -> bool {
    let xh = h.rows[row as usize].xheight;
    let mut cert = Stats::new(0, MAXSPACING - 1);
    let mut all_space = Stats::new(0, MAXSPACING - 1);
    let mut small = Stats::new(0, MAXSPACING - 1);
    let kern_estimate = all_gap_stats.median() as f32;
    let crude = ((TOSP_INIT_GUESS_KN_MULT * kern_estimate as f64) as f32)
        .max((TOSP_INIT_GUESS_XHT_MULT * xh as f64) as f32);
    let small_gaps_count = stats_count_under(all_gap_stats, crude.ceil() as i16 as i32);
    let total = all_gap_stats.get_total() as i16 as i32;
    if total <= TOSP_REDO_KERN_LIMIT
        || ((small_gaps_count as f32 / total as f32) as f64) < TOSP_ENOUGH_SMALL_GAPS
        || total - small_gaps_count < 1
    {
        return false;
    }
    let bl = h.rows[row as usize].blobs;
    let mut it = EIt::new(&h.bbl, bl);
    it.mark_cycle_pt();
    let mut prev = stats_box_next(h, row, &mut it);
    while !it.cycled_list(&h.bbl) {
        let bb = stats_box_next(h, row, &mut it);
        let (left, right) = (prev.r as i16 as i32, bb.l as i16 as i32);
        let gap_width = (right - left) as i16 as i32;
        if !ignore_big_gap(h, row, gapmap, left, right) && gap_width as f32 > crude {
            let g = gap_width as f64;
            let xhd = xh as f64;
            if g > TOSP_FUZZY_SPACE_FACTOR2 * xhd
                || (g > TOSP_FUZZY_SPACE_FACTOR1 * xhd
                    && (!TOSP_NARROW_BLOBS_NOT_CERT
                        || (!narrow_blob(xh, &prev) && !narrow_blob(xh, &bb))))
                || (wide_blob(xh, &prev) && wide_blob(xh, &bb))
            {
                cert.add(gap_width, 1);
            }
            all_space.add(gap_width, 1);
        }
        if (gap_width as f32) < crude {
            small.add(gap_width, 1);
        }
        prev = bb;
    }
    let only_small = h.lp.tosp_only_small_gaps_for_kern;
    let r = &mut h.rows[row as usize];
    if cert.get_total() >= TOSP_ENOUGH_SPACE_SAMPLES_FOR_MEDIAN {
        r.space_size = cert.median() as f32;
    } else if suspected_table && cert.get_total() > 0 {
        r.space_size = cert.mean() as f32;
    } else if all_space.get_total() >= TOSP_ENOUGH_SPACE_SAMPLES_FOR_MEDIAN {
        r.space_size = all_space.median() as f32;
    } else {
        r.space_size = all_space.mean() as f32;
    }
    if only_small {
        r.kern_size = small.median() as f32;
    } else {
        r.kern_size = all_gap_stats.median() as f32;
    }
    r.space_threshold = ((r.space_size + r.kern_size) / 2.0).floor() as i32;
    if r.kern_size >= r.space_threshold as f32
        || r.space_threshold as f32 >= r.space_size
        || r.space_threshold <= 0
    {
        r.kern_size = 0.0;
        r.space_threshold = 0;
        r.space_size = 0.0;
        return false;
    }
    true
}

// ------------------------------------------------------------------ make_prop_words
/// `peek_at_next_gap`: (next_blob_box, next_gap, next_within_xht_gap)
fn peek_at_next_gap(h: &mut Heap, row: u32, box_it: EIt) -> (TBox, i32, i32) {
    let mut it = box_it;
    let mut rit = box_it;
    let next_blob_box = h.box_next(&mut it);
    let next_reduced = reduced_box_next(h, row, &mut rit);
    if it.at_first(&h.bbl) {
        (next_blob_box, i16::MAX as i32, i16::MAX as i32)
    } else {
        let bit_beyond = h.bb[it.data() as usize].bx;
        let next_gap = (bit_beyond.l - next_blob_box.r) as i16 as i32;
        let bb2 = reduced_box_next(h, row, &mut rit);
        let nw = (bb2.l - next_reduced.r) as i16 as i32;
        (next_blob_box, next_gap, nw)
    }
}

/// `find_mean_blob_spacing`
fn find_mean_blob_spacing(h: &Heap, word: u32) -> f32 {
    let blobs = h.cbl.ids(h.ocr.werds[word as usize].cblobs);
    let (mut gap_sum, mut gap_count) = (0i32, 0i32);
    if !blobs.is_empty() {
        let mut prev_right = h.cblob_box(blobs[0]).r;
        for &b in &blobs[1..] {
            let bb = h.cblob_box(b);
            gap_sum += bb.l - prev_right;
            gap_count += 1;
            prev_right = bb.r;
        }
    }
    if gap_count > 0 {
        gap_sum as f32 / gap_count as f32
    } else {
        0.0
    }
}

/// `make_a_word_break` (new heuristic method)
fn make_a_word_break(
    h: &Heap,
    row: u32,
    blob_box: &TBox,
    prev_gap: i32,
    prev_blob_box: &TBox,
    real_current_gap: i32,
    mut within_xht_current_gap: i32,
    next_blob_box: &TBox,
    next_gap: i32,
    blanks: &mut u8,
    fuzzy_sp: &mut bool,
    fuzzy_non: &mut bool,
    prev_gap_was_a_space: &mut bool,
    break_at_next_gap: &mut bool,
) -> bool {
    let _ = blob_box;
    let r = &h.rows[row as usize];
    if *break_at_next_gap {
        *break_at_next_gap = false;
        return true;
    }
    if r.kern_size as f64 > TOSP_LARGE_KERNING * r.xheight as f64
        || (TOSP_DONT_FOOL_WITH_SMALL_KERNS >= 0.0
            && (real_current_gap as f64) < TOSP_DONT_FOOL_WITH_SMALL_KERNS * r.kern_size as f64)
    {
        within_xht_current_gap = real_current_gap;
    }
    let current_gap = if TOSP_USE_XHT_GAPS && TOSP_ONLY_USE_XHT_GAPS {
        within_xht_current_gap
    } else {
        real_current_gap
    };
    if h.lp.tosp_old_to_method {
        // old method
        let space = current_gap > r.max_nonspace;
        if space && current_gap < i16::MAX as i32 {
            if current_gap < r.min_space {
                if current_gap > r.space_threshold {
                    *blanks = 1;
                    *fuzzy_sp = true;
                    *fuzzy_non = false;
                } else {
                    *blanks = 0;
                    *fuzzy_sp = false;
                    *fuzzy_non = true;
                }
            } else {
                if r.space_size == 0.0 {
                    *blanks = 1;
                } else {
                    *blanks = (current_gap as f32 / r.space_size) as i32 as u8;
                    if *blanks < 1 {
                        *blanks = 1;
                    }
                }
                *fuzzy_sp = false;
                *fuzzy_non = false;
            }
        }
        return space;
    }
    if prev_blob_box.null_box() {
        *prev_gap_was_a_space = true;
    }
    let mut space = current_gap > r.space_threshold;
    let mut num_blanks = current_gap;
    if r.space_size > 1.0 {
        num_blanks = int_cast_rounded_f(current_gap as f32 / r.space_size);
    }
    *blanks = num_blanks.clamp(1, u8::MAX as i32) as u8;
    *fuzzy_sp = false;
    *fuzzy_non = false;
    let xh = r.xheight;
    if TOSP_USE_XHT_GAPS
        && real_current_gap <= r.max_nonspace
        && within_xht_current_gap > r.max_nonspace
    {
        space = true;
        *fuzzy_non = true;
    } else if TOSP_USE_XHT_GAPS
        && real_current_gap <= r.space_threshold
        && within_xht_current_gap > r.space_threshold
    {
        space = true;
        if TOSP_FLIP_FUZZ_KN_TO_SP {
            *fuzzy_sp = true;
        } else {
            *fuzzy_non = true;
        }
    } else if TOSP_USE_XHT_GAPS
        && real_current_gap < r.min_space
        && within_xht_current_gap >= r.min_space
    {
        space = true;
    } else if h.lp.tosp_force_wordbreak_on_punct
        && !suspected_punct_blob(h, row, prev_blob_box)
        && suspected_punct_blob(h, row, blob_box)
    {
        *break_at_next_gap = true;
    } else if current_gap < r.min_space && current_gap > r.space_threshold {
        let fuzzy_sp_to_kn_limit = if TOSP_PASS_WIDE_FUZZ_SP_TO_CONTEXT > 0.0 {
            (r.kern_size as f64
                + TOSP_PASS_WIDE_FUZZ_SP_TO_CONTEXT * (r.space_size - r.kern_size) as f64)
                as f32
        } else {
            99999.0
        };
        let flip = |space: &mut bool, fsp: &mut bool, fnon: &mut bool| {
            if TOSP_ALL_FLIPS_FUZZY || current_gap as f32 > fuzzy_sp_to_kn_limit {
                if TOSP_FLIP_FUZZ_SP_TO_KN {
                    *fnon = true;
                } else {
                    *fsp = true;
                }
            } else {
                *space = false;
            }
        };
        if prev_blob_box.width() > 0
            && narrow_blob(xh, prev_blob_box)
            && *prev_gap_was_a_space
            && current_gap as f64 <= TOSP_GAP_FACTOR * prev_gap as f64
        {
            flip(&mut space, fuzzy_sp, fuzzy_non);
        } else if prev_blob_box.width() > 0
            && narrow_blob(xh, prev_blob_box)
            && !*prev_gap_was_a_space
            && current_gap as f64 * TOSP_GAP_FACTOR <= prev_gap as f64
        {
            flip(&mut space, fuzzy_sp, fuzzy_non);
        } else if next_blob_box.width() > 0
            && narrow_blob(xh, next_blob_box)
            && next_gap > r.space_threshold
            && current_gap as f64 <= TOSP_GAP_FACTOR * next_gap as f64
        {
            flip(&mut space, fuzzy_sp, fuzzy_non);
        } else if next_blob_box.width() > 0
            && narrow_blob(xh, next_blob_box)
            && next_gap <= r.space_threshold
            && current_gap as f64 * TOSP_GAP_FACTOR <= next_gap as f64
        {
            flip(&mut space, fuzzy_sp, fuzzy_non);
        } else if (next_blob_box.width() > 0 && narrow_blob(xh, next_blob_box))
            || (prev_blob_box.width() > 0 && narrow_blob(xh, prev_blob_box))
        {
            *fuzzy_sp = true;
        }
    } else if current_gap > r.max_nonspace && current_gap <= r.space_threshold {
        let mx = prev_gap.max(next_gap) as f64;
        if prev_blob_box.width() > 0
            && next_blob_box.width() > 0
            && current_gap as f64 >= h.lp.tosp_kern_gap_factor1 * mx
            && wide_blob(xh, prev_blob_box)
            && wide_blob(xh, next_blob_box)
        {
            space = true;
            if TOSP_FLIP_FUZZ_KN_TO_SP
                && (TOSP_FLIP_CAUTION <= 0.0
                    || TOSP_FLIP_CAUTION * r.kern_size as f64 > r.space_size as f64)
            {
                *fuzzy_sp = true;
            } else {
                *fuzzy_non = true;
            }
        } else if prev_blob_box.width() > 0
            && next_blob_box.width() > 0
            && current_gap > 5
            && current_gap as f64 >= h.lp.tosp_kern_gap_factor2 * mx
            && !(narrow_blob(xh, prev_blob_box) || suspected_punct_blob(h, row, prev_blob_box))
            && !(narrow_blob(xh, next_blob_box) || suspected_punct_blob(h, row, next_blob_box))
        {
            space = true;
            *fuzzy_non = true;
        } else if TOSP_KERN_GAP_FACTOR3 > 0.0
            && prev_blob_box.width() > 0
            && next_blob_box.width() > 0
            && current_gap as f64 >= TOSP_KERN_GAP_FACTOR3 * mx
            && (!TOSP_RULE_9_TEST_PUNCT
                || (!suspected_punct_blob(h, row, prev_blob_box)
                    && !suspected_punct_blob(h, row, next_blob_box)))
        {
            space = true;
            *fuzzy_non = true;
        }
    }
    *prev_gap_was_a_space = space && !*fuzzy_non;
    space
}

/// `Textord::make_prop_words`: ROW from a proportional TO_ROW (NIL = empty).
pub fn make_prop_words(h: &mut Heap, row: u32) -> u32 {
    let mut prev_fuzzy_sp;
    let mut prev_fuzzy_non;
    let mut prev_blanks: u8;
    let (mut fuzzy_sp, mut fuzzy_non) = (false, false);
    let mut blanks: u8 = 0;
    let mut prev_gap_was_a_space = false;
    let mut break_at_next_gap = false;
    let cblobs = h.cbl.new_list();
    let mut cblob_it = EIt::new(&h.cbl, cblobs);
    let words = h.ocr.werdl.new_list();
    let mut word_it = EIt::new(&h.ocr.werdl, words);
    let mut rep: Vec<u32> = std::mem::take(&mut h.rows[row as usize].rep_words);
    rep.reverse();
    let mut next_rep_char_word_right: i32 = match rep.last() {
        Some(&w) => h.werd_box(w).r,
        None => i32::MAX,
    };
    let mut prev_x: i32 = -(i16::MAX as i32);
    let bl = h.rows[row as usize].blobs;
    let mut box_it = EIt::new(&h.bbl, bl);
    let mut bol = true;
    prev_blanks = 0;
    prev_fuzzy_sp = false;
    prev_fuzzy_non = false;
    let (mut prev_gap, mut current_gap, mut next_gap) =
        (i16::MAX as i32, i16::MAX as i32, i16::MAX as i32);
    let (mut prev_within, mut current_within, mut next_within) =
        (i16::MAX as i32, i16::MAX as i32, i16::MAX as i32);
    let mut prev_blob_box = TBox::NULL;
    let mut next_blob_box;
    // 5.5.4: degenerate rows may have space_size 0; the repeated-char blank counts below divide by a
    // fallback larger than any int16 gap instead (floor -> 0 -> raised to 1). Up to 5.5.3 the division
    // by zero gave inf -> uint8 (255 on arm64).
    let space_size = {
        let s = h.rows[row as usize].space_size;
        if s > 0.0 { s } else { i16::MAX as f32 + 1.0 }
    };
    if box_it.empty(&h.bbl) {
        h.rows[row as usize].rep_words = rep.into_iter().rev().collect();
        return NIL;
    }
    if h.bb[box_it.data() as usize].bx.l > next_rep_char_word_right {
        let word = rep.pop().unwrap();
        word_it.add_after_then_move(&mut h.ocr.werdl, word);
        let w = &mut h.ocr.werds[word as usize];
        w.set_flag(W_BOL, true);
        bol = false;
        w.blanks = 0;
        w.set_flag(W_FUZZY_SP, false);
        w.set_flag(W_FUZZY_NON, false);
        let repetition_spacing = find_mean_blob_spacing(h, word);
        current_gap = (h.bb[box_it.data() as usize].bx.l - next_rep_char_word_right) as i16 as i32;
        current_within = current_gap;
        if current_gap as f64 > TOSP_REP_SPACE * repetition_spacing as f64 {
            prev_blanks = (current_gap as f32 / space_size).floor() as u8;
            if prev_blanks < 1 {
                prev_blanks = 1;
            }
        } else {
            prev_blanks = 0;
        }
        prev_fuzzy_sp = false;
        prev_fuzzy_non = false;
        next_rep_char_word_right = match rep.last() {
            Some(&w) => h.werd_box(w).r,
            None => i32::MAX,
        };
    }
    let (nb, ng, nw) = peek_at_next_gap(h, row, box_it);
    next_blob_box = nb;
    next_gap = ng;
    next_within = nw;
    loop {
        let bblob = box_it.data();
        let blob_box = h.bb[bblob as usize].bx;
        if h.bb[bblob as usize].joined {
            let cb = h.bb[bblob as usize].cblob;
            h.bb[bblob as usize].cblob = NIL;
            if cb != NIL {
                let dst = h.cblobs[cblob_it.data() as usize].outlines;
                let src = h.cblobs[cb as usize].outlines;
                let mut cout = EIt::new(&h.ols.links, dst);
                cout.move_to_last(&h.ols.links);
                cout.add_list_after(&mut h.ols.links, src);
            }
        } else {
            let cb = h.bb[bblob as usize].cblob;
            if cb != NIL {
                h.bb[bblob as usize].owns_cblob = false;
                cblob_it.add_after_then_move(&mut h.cbl, cb);
            }
            prev_x = blob_box.r;
        }
        box_it.forward(&h.bbl);
        let bblob = box_it.data();
        let blob_box = h.bb[bblob as usize].bx;
        if !h.bb[bblob as usize].joined && h.bb[bblob as usize].cblob != NIL {
            prev_gap = current_gap;
            prev_within = current_within;
            prev_blob_box = next_blob_box;
            current_gap = next_gap;
            current_within = next_within;
            let (nb, ng, nw) = peek_at_next_gap(h, row, box_it);
            next_blob_box = nb;
            next_gap = ng;
            next_within = nw;
            let (prev_gap_arg, next_gap_arg) = if TOSP_ONLY_USE_XHT_GAPS {
                (prev_within, next_within)
            } else {
                (prev_gap, next_gap)
            };
            if blob_box.l > next_rep_char_word_right
                || make_a_word_break(
                    h,
                    row,
                    &blob_box,
                    prev_gap_arg,
                    &prev_blob_box,
                    current_gap,
                    current_within,
                    &next_blob_box,
                    next_gap_arg,
                    &mut blanks,
                    &mut fuzzy_sp,
                    &mut fuzzy_non,
                    &mut prev_gap_was_a_space,
                    &mut break_at_next_gap,
                )
                || box_it.at_first(&h.bbl)
            {
                let mut word = h.new_werd(cblobs, prev_blanks);
                word_it.add_after_then_move(&mut h.ocr.werdl, word);
                {
                    let w = &mut h.ocr.werds[word as usize];
                    if bol {
                        w.set_flag(W_BOL, true);
                        bol = false;
                    }
                    if prev_fuzzy_sp {
                        w.set_flag(W_FUZZY_SP, true);
                    } else if prev_fuzzy_non {
                        w.set_flag(W_FUZZY_NON, true);
                    }
                }
                if blob_box.l > next_rep_char_word_right {
                    word = rep.pop().unwrap();
                    word_it.add_after_then_move(&mut h.ocr.werdl, word);
                    let repetition_spacing = find_mean_blob_spacing(h, word);
                    current_gap = (h.werd_box(word).l - prev_x) as i16 as i32;
                    current_within = current_gap;
                    if current_gap as f64 > TOSP_REP_SPACE * repetition_spacing as f64 {
                        blanks = (current_gap as f32 / space_size).floor() as u8;
                        if blanks < 1 {
                            blanks = 1;
                        }
                    } else {
                        blanks = 0;
                    }
                    {
                        let w = &mut h.ocr.werds[word as usize];
                        w.blanks = blanks;
                        w.set_flag(W_FUZZY_SP, false);
                        w.set_flag(W_FUZZY_NON, false);
                    }
                    current_gap = (blob_box.l - next_rep_char_word_right) as i16 as i32;
                    if current_gap as f64 > TOSP_REP_SPACE * repetition_spacing as f64 {
                        blanks = (current_gap as f32 / space_size) as u8;
                        if blanks < 1 {
                            blanks = 1;
                        }
                    } else {
                        blanks = 0;
                    }
                    fuzzy_sp = false;
                    fuzzy_non = false;
                    next_rep_char_word_right = match rep.last() {
                        Some(&w) => h.werd_box(w).r,
                        None => i32::MAX,
                    };
                }
                if box_it.at_first(&h.bbl) && rep.is_empty() {
                    h.ocr.werds[word as usize].set_flag(W_EOL, true);
                } else {
                    prev_blanks = blanks;
                    prev_fuzzy_sp = fuzzy_sp;
                    prev_fuzzy_non = fuzzy_non;
                }
            }
        }
        if box_it.at_first(&h.bbl) {
            break;
        }
    }
    while let Some(word) = rep.pop() {
        word_it.add_after_then_move(&mut h.ocr.werdl, word);
        let repetition_spacing = find_mean_blob_spacing(h, word);
        let cg = (h.werd_box(word).l - prev_x) as i16 as i32;
        if cg as f64 > TOSP_REP_SPACE * repetition_spacing as f64 {
            blanks = (cg as f32 / space_size).floor() as u8;
            if blanks < 1 {
                blanks = 1;
            }
        } else {
            blanks = 0;
        }
        let wb = h.werd_box(word);
        let w = &mut h.ocr.werds[word as usize];
        w.blanks = blanks;
        w.set_flag(W_FUZZY_SP, false);
        w.set_flag(W_FUZZY_NON, false);
        prev_x = wb.r;
        if rep.is_empty() {
            w.set_flag(W_EOL, true);
        }
    }
    let (kern, space) = (
        h.rows[row as usize].kern_size as i16 as i32,
        h.rows[row as usize].space_size as i16 as i32,
    );
    let real_row = h.new_ocr_row_from(row, kern, space);
    let wl = h.ocr.rows[real_row as usize].words;
    let mut wit = EIt::new(&h.ocr.werdl, wl);
    wit.add_list_after(&mut h.ocr.werdl, words);
    h.recalc_row_box(real_row);
    let _ = (prev_gap, prev_within);
    real_row
}
