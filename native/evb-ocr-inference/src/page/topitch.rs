// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/topitch.cpp, src/textord/pithsync.cpp
//   (C) Copyright 1993, Hewlett-Packard Ltd.
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! topitch.cpp + pithsync.cpp port: fixed-pitch type detection.
//! `compute_fixed_pitch`, `compute_block_pitch`, `find_repeated_chars`, `compute_rows_pitch`,
//! `row_pitch_stats`, `find_row_pitch`, `count_pitch_stats`, `try_rows_fixed`, `fixed_pitch_row`,
//! `count_block_votes`, `fix_row_pitch`, `tune_row_pitch`, `compute_pitch_sd` (default
//! `compute_pitch_sd2` with `pitsync_linear_version` = 6), `check_pitch_sync2` -> `check_pitch_sync3`,
//! FPCUTPT (`setup`, `assign`, `assign_cheap`).
//!
//! Paths unreachable with the default parameters were not ported: `try_doc_fixed` (textord_blockndoc_fixed
//! off -> immediately false), `tune_row_pitch2` (textord_fast_pitch_test off), the old `check_pitch_sync`
//! (pitsync1, `pitsync_linear_version & 3 <= 1`), the old `check_pitch_sync2` body (when version >= 4
//! `check_pitch_sync3` is called directly), the CJK model (`compute_fixed_pitch_cjk`).
//! float/double types and libtesseract's FMA fusions (per the disassembly) are preserved.
#![allow(dead_code)]
#![allow(unused_assignments)]
#![allow(clippy::too_many_arguments)]

use super::blobbox::{Heap, PitchType};
use super::elist::EIt;
use super::geom::{ICoord, Stats};
use super::makerow::{TEXTORD_MIN_XHEIGHT, mark_repeated_chars};
use super::ocr::{W_DONT_CHOP, W_REP_CHAR};
use super::wordseg::make_real_word;
use crate::act::ContractFma;

// tovars.cpp / topitch.cpp / pitsync1.cpp defaults
const TEXTORD_DOTMATRIX_GAP: i32 = 3;
const TEXTORD_DEBUG_BLOCK: i32 = 0;
const TEXTORD_PITCH_RANGE: i32 = 2;
const TEXTORD_WORDSTATS_SMOOTH_FACTOR: f64 = 0.05;
const TEXTORD_WORDS_MAXSPACE: f64 = 4.0;
const TEXTORD_WORDS_DEFAULT_MAXSPACE: f64 = 3.5;
const TEXTORD_WORDS_DEFAULT_NONSPACE: f64 = 0.2;
const TEXTORD_WORDS_PITCHSD_THRESHOLD: f64 = 0.040;
const TEXTORD_WORDS_DEF_FIXED: f64 = 0.016;
const TEXTORD_WORDS_DEF_PROP: f64 = 0.090;
const TEXTORD_WORDS_VETO_POWER: i32 = 5;
const TEXTORD_PITCH_ROWSIMILARITY: f64 = 0.08;
const WORDS_INITIAL_LOWER: f64 = 0.5;
const WORDS_INITIAL_UPPER: f64 = 0.15;
const WORDS_DEFAULT_PROP_NONSPACE: f64 = 0.25;
const WORDS_DEFAULT_FIXED_SPACE: f64 = 0.75;
const WORDS_DEFAULT_FIXED_LIMIT: f64 = 0.6;
const TEXTORD_SPACESIZE_RATIOPROP: f64 = 2.0;
const TEXTORD_FPIQR_RATIO: f64 = 1.5;
const TEXTORD_MAX_PITCH_IQR: f64 = 0.20;
const TEXTORD_PROJECTION_SCALE: f64 = 0.200;
const TEXTORD_BALANCE_FACTOR: f64 = 1.0;
const PITSYNC_LINEAR_VERSION: i32 = 6;
const PITSYNC_JOINED_EDGE: f64 = 0.75;
const BLOCK_STATS_CLUSTERS: usize = 10;

/// `compute_fixed_pitch` (CJK model off)
pub fn compute_fixed_pitch(h: &mut Heap, tbs: &[u32], _gradient: f32) {
    // compute_block_pitch of every block. The rows' vertical projections only read the row's blobs (after
    // the block's find_repeated_chars) and write the row: the block setup and repeated characters run
    // first in block order, then all projections in parallel, then the per-row pitch analysis in order.
    let mut with_rows = Vec::new();
    for &tb in tbs {
        if block_pitch_setup(h, tb) {
            with_rows.push(tb);
        }
    }
    let rows: Vec<u32> = with_rows
        .iter()
        .flat_map(|&tb| h.rowl.ids(h.to_blocks[tb as usize].rows))
        .collect();
    let hr: &Heap = h;
    let projs = super::par::map(&rows, 8, |&r| hr.vertical_projection_of(r));
    for (&r, p) in rows.iter().zip(projs) {
        if let Some((l, rt, proj)) = p {
            let row = &mut h.rows[r as usize];
            row.projection_left = l;
            row.projection_right = rt;
            row.projection = proj;
        }
    }
    for (i, &tb) in tbs.iter().enumerate() {
        if with_rows.contains(&tb) {
            compute_rows_pitch_projected(h, tb, i as i32 + 1);
        }
    }
    // try_doc_fixed: textord_blockndoc_fixed off -> false
    // The lines' pitch tuning (tune_row_pitch) only reads the heap and its line; try_rows_fixed of a block
    // writes only that block's lines and decision. So the tuning of every line of every block is computed
    // up front in one parallel batch and applied in the original block/row order (identical result).
    let mut todo = Vec::new();
    for &tb in tbs {
        let blk = h.to_blocks[tb as usize].block;
        if h.ocr.blocks[blk as usize].is_text() {
            todo.extend(
                h.rowl
                    .ids(h.to_blocks[tb as usize].rows)
                    .into_iter()
                    .filter(|&r| h.rows[r as usize].fixed_pitch > 0.0),
            );
        }
    }
    let hr: &Heap = h;
    let tuned_all = super::par::map(&todo, 1, |&row| tune_fixed_pitch_row(hr, row));
    let mut tuned = todo
        .into_iter()
        .zip(tuned_all)
        .collect::<std::collections::HashMap<u32, TunedRow>>();
    for (i, &tb) in tbs.iter().enumerate() {
        try_rows_fixed(h, tb, i as i32 + 1, &mut tuned);
    }
    let mut block_index = 1;
    for &tb in tbs {
        let blk = h.to_blocks[tb as usize].block;
        if !h.ocr.blocks[blk as usize].is_text() {
            continue;
        }
        let rows = h.rowl.ids(h.to_blocks[tb as usize].rows);
        for row in rows {
            fix_row_pitch(h, row, tbs, block_index);
        }
        block_index += 1;
    }
}

/// `fix_row_pitch`
fn fix_row_pitch(h: &mut Heap, bad_row: u32, tbs: &[u32], block_target: i32) {
    let (mut block_votes, mut like_votes, mut other_votes) = (0i32, 0i32, 0i32);
    let br = &h.rows[bad_row as usize];
    let maxwidth = (br.xheight as f64 * TEXTORD_WORDS_MAXSPACE).ceil() as i32;
    let mut block_stats = Stats::new(0, 1);
    let mut like_stats = Stats::new(0, 1);
    if br.pitch_decision != PitchType::DefFixed && br.pitch_decision != PitchType::DefProp {
        block_stats.set_range(0, maxwidth - 1);
        like_stats.set_range(0, maxwidth - 1);
        let (bxh, basc, ballcaps) = (br.xheight, br.ascrise, br.all_caps);
        let mut block_index = 1;
        let sim = TEXTORD_PITCH_ROWSIMILARITY;
        for &tb in tbs {
            let blk = h.to_blocks[tb as usize].block;
            if !h.ocr.blocks[blk as usize].is_text() {
                continue;
            }
            for row in h.rowl.ids(h.to_blocks[tb as usize].rows) {
                let r = &h.rows[row as usize];
                let similar = (ballcaps
                    && ((r.xheight + r.ascrise) as f64) < ((bxh + basc) as f64) * (1.0 + sim)
                    && ((r.xheight + r.ascrise) as f64) > ((bxh + basc) as f64) * (1.0 - sim))
                    || (!ballcaps
                        && (r.xheight as f64) < bxh as f64 * (1.0 + sim)
                        && (r.xheight as f64) > bxh as f64 * (1.0 - sim));
                let d = r.pitch_decision;
                if similar {
                    if block_index == block_target {
                        match d {
                            PitchType::DefFixed => {
                                block_votes += TEXTORD_WORDS_VETO_POWER;
                                block_stats.add(r.fixed_pitch as i32, TEXTORD_WORDS_VETO_POWER);
                            }
                            PitchType::MaybeFixed | PitchType::CorrFixed => {
                                block_votes += 1;
                                block_stats.add(r.fixed_pitch as i32, 1);
                            }
                            PitchType::DefProp => block_votes -= TEXTORD_WORDS_VETO_POWER,
                            PitchType::MaybeProp | PitchType::CorrProp => block_votes -= 1,
                            PitchType::Dunno => {}
                        }
                    } else {
                        match d {
                            PitchType::DefFixed => {
                                like_votes += TEXTORD_WORDS_VETO_POWER;
                                like_stats.add(r.fixed_pitch as i32, TEXTORD_WORDS_VETO_POWER);
                            }
                            PitchType::MaybeFixed | PitchType::CorrFixed => {
                                like_votes += 1;
                                like_stats.add(r.fixed_pitch as i32, 1);
                            }
                            PitchType::DefProp => like_votes -= TEXTORD_WORDS_VETO_POWER,
                            PitchType::MaybeProp | PitchType::CorrProp => like_votes -= 1,
                            PitchType::Dunno => {}
                        }
                    }
                } else {
                    match d {
                        PitchType::DefFixed => other_votes += TEXTORD_WORDS_VETO_POWER,
                        PitchType::MaybeFixed | PitchType::CorrFixed => other_votes += 1,
                        PitchType::DefProp => other_votes -= TEXTORD_WORDS_VETO_POWER,
                        PitchType::MaybeProp | PitchType::CorrProp => other_votes -= 1,
                        PitchType::Dunno => {}
                    }
                }
            }
            block_index += 1;
        }
        let r = &mut h.rows[bad_row as usize];
        if block_votes > TEXTORD_WORDS_VETO_POWER {
            r.fixed_pitch = block_stats.ile(0.5) as f32;
            r.pitch_decision = PitchType::CorrFixed;
        } else if block_votes <= TEXTORD_WORDS_VETO_POWER && like_votes > 0 {
            r.fixed_pitch = like_stats.ile(0.5) as f32;
            r.pitch_decision = PitchType::CorrFixed;
        } else {
            r.pitch_decision = PitchType::CorrProp;
        }
    }
    let _ = other_votes;
    let dec = h.rows[bad_row as usize].pitch_decision;
    if dec == PitchType::CorrFixed {
        {
            let r = &mut h.rows[bad_row as usize];
            if r.fixed_pitch < TEXTORD_MIN_XHEIGHT as f32 {
                if block_votes > 0 {
                    r.fixed_pitch = block_stats.ile(0.5) as f32;
                } else if block_votes == 0 && like_votes > 0 {
                    r.fixed_pitch = like_stats.ile(0.5) as f32;
                } else {
                    r.fixed_pitch = r.xheight;
                }
            }
            if r.fixed_pitch < TEXTORD_MIN_XHEIGHT as f32 {
                r.fixed_pitch = TEXTORD_MIN_XHEIGHT as f32;
            }
            r.kern_size = r.fixed_pitch / 4.0;
            r.min_space = (r.fixed_pitch as f64 * 0.6) as i32;
            r.max_nonspace = (r.fixed_pitch as f64 * 0.4) as i32;
            r.space_threshold = (r.min_space + r.max_nonspace) / 2;
            r.space_size = r.fixed_pitch;
        }
        let r = &h.rows[bad_row as usize];
        if r.char_cells.is_empty() && !h.bbl.empty(r.blobs) {
            let space = (r.fixed_pitch + (r.max_nonspace * 3) as f32) / 4.0;
            let mut pitch = r.fixed_pitch;
            let mut cells = Vec::new();
            let mut sp_sd = 0f32;
            let mut mid_cuts = 0i16;
            tune_row_pitch(
                h,
                bad_row,
                space,
                &mut pitch,
                &mut sp_sd,
                &mut mid_cuts,
                &mut cells,
            );
            let r = &mut h.rows[bad_row as usize];
            r.fixed_pitch = pitch;
            r.char_cells = cells;
        }
    } else if dec == PitchType::CorrProp || dec == PitchType::DefProp {
        let r = &mut h.rows[bad_row as usize];
        r.fixed_pitch = 0.0;
        r.char_cells.clear();
    }
}

/// The part of `compute_block_pitch` before the rows' projections: block defaults and
/// `find_repeated_chars`. Returns whether the block has rows.
fn block_pitch_setup(h: &mut Heap, tb: u32) -> bool {
    {
        let b = &mut h.to_blocks[tb as usize];
        b.min_space = (b.xheight as f64 * h.lp.textord_words_default_minspace).floor() as i32;
        b.max_nonspace = (b.xheight as f64 * TEXTORD_WORDS_DEFAULT_NONSPACE).ceil() as i32;
        b.fixed_pitch = 0.0;
        b.space_size = b.min_space as f32;
        b.kern_size = b.max_nonspace as f32;
        b.pr_nonsp = (b.xheight as f64 * WORDS_DEFAULT_PROP_NONSPACE) as f32;
        b.pr_space = (b.pr_nonsp as f64 * TEXTORD_SPACESIZE_RATIOPROP) as f32;
    }
    if h.rowl.empty(h.to_blocks[tb as usize].rows) {
        return false;
    }
    find_repeated_chars(h, tb);
    true
}

/// `compute_rows_pitch` with the rows' projections already computed.
fn compute_rows_pitch_projected(h: &mut Heap, tb: u32, block_index: i32) {
    for row in h.rowl.ids(h.to_blocks[tb as usize].rows) {
        let maxwidth = (h.rows[row as usize].xheight as f64 * TEXTORD_WORDS_MAXSPACE).ceil() as i32;
        if row_pitch_stats(h, row, maxwidth)
            && find_row_pitch(h, row, maxwidth, TEXTORD_DOTMATRIX_GAP + 1, tb, block_index)
        {
            let r = &mut h.rows[row as usize];
            if r.fixed_pitch == 0.0 {
                r.space_size = r.pr_space;
                r.kern_size = r.pr_nonsp;
            }
        } else {
            let r = &mut h.rows[row as usize];
            r.fixed_pitch = 0.0;
            r.pitch_decision = PitchType::Dunno;
        }
    }
}

/// `compute_block_pitch`
fn compute_block_pitch(h: &mut Heap, tb: u32, block_index: i32) {
    {
        let b = &mut h.to_blocks[tb as usize];
        b.min_space = (b.xheight as f64 * h.lp.textord_words_default_minspace).floor() as i32;
        b.max_nonspace = (b.xheight as f64 * TEXTORD_WORDS_DEFAULT_NONSPACE).ceil() as i32;
        b.fixed_pitch = 0.0;
        b.space_size = b.min_space as f32;
        b.kern_size = b.max_nonspace as f32;
        b.pr_nonsp = (b.xheight as f64 * WORDS_DEFAULT_PROP_NONSPACE) as f32;
        b.pr_space = (b.pr_nonsp as f64 * TEXTORD_SPACESIZE_RATIOPROP) as f32;
    }
    if !h.rowl.empty(h.to_blocks[tb as usize].rows) {
        find_repeated_chars(h, tb);
        compute_rows_pitch(h, tb, block_index);
    }
}

/// `compute_rows_pitch`
fn compute_rows_pitch(h: &mut Heap, tb: u32, block_index: i32) {
    for row in h.rowl.ids(h.to_blocks[tb as usize].rows) {
        h.compute_vertical_projection(row);
        let maxwidth = (h.rows[row as usize].xheight as f64 * TEXTORD_WORDS_MAXSPACE).ceil() as i32;
        if row_pitch_stats(h, row, maxwidth)
            && find_row_pitch(h, row, maxwidth, TEXTORD_DOTMATRIX_GAP + 1, tb, block_index)
        {
            let r = &mut h.rows[row as usize];
            if r.fixed_pitch == 0.0 {
                r.space_size = r.pr_space;
                r.kern_size = r.pr_nonsp;
            }
        } else {
            let r = &mut h.rows[row as usize];
            r.fixed_pitch = 0.0;
            r.pitch_decision = PitchType::Dunno;
        }
    }
}

/// `try_rows_fixed`
/// `tuned`: the lines' pitch tunings computed in advance (see [`compute_fixed_pitch`]); missing ones are computed here.
fn try_rows_fixed(
    h: &mut Heap,
    tb: u32,
    block_index: i32,
    tuned: &mut std::collections::HashMap<u32, TunedRow>,
) {
    let blk = h.to_blocks[tb as usize].block;
    let rows: Vec<u32> = h.rowl.ids(h.to_blocks[tb as usize].rows);
    for row in rows {
        if h.rows[row as usize].fixed_pitch > 0.0
            && fixed_pitch_row(h, row, blk, block_index, tuned.remove(&row))
        {
            let r = &mut h.rows[row as usize];
            if r.fixed_pitch == 0.0 {
                r.space_size = r.pr_space;
                r.kern_size = r.pr_nonsp;
            }
        }
    }
    let (mut def_fixed, mut def_prop, mut maybe_fixed, mut maybe_prop) = (0, 0, 0, 0);
    for row in h.rowl.ids(h.to_blocks[tb as usize].rows) {
        match h.rows[row as usize].pitch_decision {
            PitchType::DefProp => def_prop += 1,
            PitchType::MaybeProp => maybe_prop += 1,
            PitchType::DefFixed => def_fixed += 1,
            PitchType::MaybeFixed => maybe_fixed += 1,
            _ => {}
        }
    }
    let v = TEXTORD_WORDS_VETO_POWER;
    let b = &mut h.to_blocks[tb as usize];
    b.pitch_decision = if def_fixed > def_prop * v {
        PitchType::DefFixed
    } else if def_prop > def_fixed * v {
        PitchType::DefProp
    } else if def_fixed > 0 || def_prop > 0 {
        PitchType::Dunno
    } else if maybe_fixed > maybe_prop * v {
        PitchType::MaybeFixed
    } else if maybe_prop > maybe_fixed * v {
        PitchType::MaybeProp
    } else {
        PitchType::Dunno
    };
}

/// `row_pitch_stats`
fn row_pitch_stats(h: &mut Heap, row: u32, maxwidth: i32) -> bool {
    let xh = h.rows[row as usize].xheight;
    let smooth_factor = (xh as f64 * TEXTORD_WORDSTATS_SMOOTH_FACTOR + 1.5) as i32;
    let mut gap_stats = Stats::new(0, maxwidth - 1);
    let bl = h.rows[row as usize].blobs;
    let mut it = EIt::new(&h.bbl, bl);
    if !it.empty(&h.bbl) {
        let mut prev_x = h.bb[it.data() as usize].bx.r;
        it.forward(&h.bbl);
        while !it.at_first(&h.bbl) {
            let b = &h.bb[it.data() as usize];
            if !b.joined {
                if b.bx.l - prev_x < maxwidth {
                    gap_stats.add(b.bx.l - prev_x, 1);
                }
                prev_x = b.bx.r;
            }
            it.forward(&h.bbl);
        }
    }
    if gap_stats.get_total() == 0 {
        return false;
    }
    let mut cluster_count = 0;
    let lower = (xh as f64 * WORDS_INITIAL_LOWER) as f32;
    let upper = (xh as f64 * WORDS_INITIAL_UPPER) as f32;
    gap_stats.smooth(smooth_factor);
    let mut cluster_stats: Vec<Stats> = (0..=BLOCK_STATS_CLUSTERS)
        .map(|_| Stats::new(0, 1))
        .collect();
    loop {
        let prev_count = cluster_count;
        cluster_count = gap_stats.cluster(
            lower,
            upper,
            TEXTORD_SPACESIZE_RATIOPROP as f32,
            BLOCK_STATS_CLUSTERS as i32,
            &mut cluster_stats,
        );
        if !(cluster_count > prev_count && cluster_count < BLOCK_STATS_CLUSTERS as i32) {
            break;
        }
    }
    if cluster_count < 1 {
        return false;
    }
    let cc = cluster_count as usize;
    let mut gaps: Vec<f32> = (0..cc)
        .map(|i| cluster_stats[i + 1].ile(0.5) as f32)
        .collect();
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let r = &mut h.rows[row as usize];
    let lower = (xh as f64 * WORDS_DEFAULT_PROP_NONSPACE) as f32;
    let upper = (xh as f64 * h.lp.textord_words_min_minspace) as f32;
    let mut gi = 0;
    while gi < cc && gaps[gi] < lower {
        gi += 1;
    }
    if gi == 0 {
        if cc > 1 {
            r.pr_nonsp = gaps[0];
            r.pr_space = gaps[1];
        } else {
            r.pr_nonsp = lower;
            r.pr_space = gaps[0];
        }
    } else {
        r.pr_nonsp = gaps[gi - 1];
        while gi < cc && gaps[gi] < upper {
            gi += 1;
        }
        if gi == cc {
            r.pr_space = (lower as f64 * TEXTORD_SPACESIZE_RATIOPROP) as f32;
        } else {
            r.pr_space = gaps[gi];
        }
    }
    let upper = (xh as f64 * WORDS_DEFAULT_FIXED_SPACE) as f32;
    gi = 0;
    while gi < cc && gaps[gi] < upper {
        gi += 1;
    }
    if gi == 0 {
        r.fp_nonsp = upper;
        r.fp_space = gaps[0];
    } else {
        r.fp_nonsp = gaps[gi - 1];
        r.fp_space = if gi == cc { xh } else { gaps[gi] };
    }
    true
}

/// `find_row_pitch`
fn find_row_pitch(
    h: &mut Heap,
    row: u32,
    maxwidth: i32,
    dm_gap: i32,
    tb: u32,
    _block_index: i32,
) -> bool {
    let mut gap_stats = Stats::new(0, maxwidth - 1);
    let mut pitch_stats = Stats::new(0, maxwidth - 1);
    let (xh, fp_space, fp_nonsp) = {
        let r = &mut h.rows[row as usize];
        r.fixed_pitch = 0.0;
        (r.xheight, r.fp_space, r.fp_nonsp)
    };
    let mut initial_pitch = fp_space;
    if initial_pitch as f64 > xh as f64 * (1.0 + WORDS_DEFAULT_FIXED_LIMIT) {
        initial_pitch = xh;
    }
    let mut non_space = fp_nonsp;
    if non_space > initial_pitch {
        non_space = initial_pitch;
    }
    let mut min_space = (initial_pitch + non_space) / 2.0;
    let (dm_gap_iqr, dm_pitch_iqr, dm_pitch);
    if !count_pitch_stats(
        h,
        row,
        &mut gap_stats,
        &mut pitch_stats,
        initial_pitch,
        min_space,
        true,
        false,
        dm_gap,
    ) {
        dm_gap_iqr = 0.0001f32;
        dm_pitch_iqr = maxwidth as f32 * 2.0;
        dm_pitch = initial_pitch;
    } else {
        dm_gap_iqr = (gap_stats.ile(0.75) - gap_stats.ile(0.25)) as f32;
        dm_pitch_iqr = (pitch_stats.ile(0.75) - pitch_stats.ile(0.25)) as f32;
        dm_pitch = pitch_stats.ile(0.5) as f32;
    }
    gap_stats.clear();
    pitch_stats.clear();
    let (mut gap_iqr, mut pitch_iqr);
    if !count_pitch_stats(
        h,
        row,
        &mut gap_stats,
        &mut pitch_stats,
        initial_pitch,
        min_space,
        true,
        false,
        0,
    ) {
        gap_iqr = 0.0001f32;
        pitch_iqr = maxwidth as f32 * 3.0;
    } else {
        gap_iqr = (gap_stats.ile(0.75) - gap_stats.ile(0.25)) as f32;
        pitch_iqr = (pitch_stats.ile(0.75) - pitch_stats.ile(0.25)) as f32;
        initial_pitch = pitch_stats.ile(0.5) as f32;
        if min_space > initial_pitch
            && count_pitch_stats(
                h,
                row,
                &mut gap_stats,
                &mut pitch_stats,
                initial_pitch,
                initial_pitch,
                true,
                false,
                0,
            )
        {
            min_space = initial_pitch;
            gap_iqr = (gap_stats.ile(0.75) - gap_stats.ile(0.25)) as f32;
            pitch_iqr = (pitch_stats.ile(0.75) - pitch_stats.ile(0.25)) as f32;
            initial_pitch = pitch_stats.ile(0.5) as f32;
        }
    }
    let _ = min_space;
    if pitch_iqr > maxwidth as f32 && dm_pitch_iqr > maxwidth as f32 {
        h.rows[row as usize].pitch_decision = PitchType::Dunno;
        return false;
    }
    let (pitch, used_dm_model);
    if pitch_iqr * dm_gap_iqr <= dm_pitch_iqr * gap_iqr {
        gap_iqr = (gap_stats.ile(0.75) - gap_stats.ile(0.25)) as f32;
        pitch_iqr = (pitch_stats.ile(0.75) - pitch_stats.ile(0.25)) as f32;
        pitch = pitch_stats.ile(0.5) as f32;
        used_dm_model = false;
    } else {
        gap_iqr = dm_gap_iqr;
        pitch_iqr = dm_pitch_iqr;
        pitch = dm_pitch;
        used_dm_model = true;
    }
    let bxh = h.to_blocks[tb as usize].xheight;
    let r = &mut h.rows[row as usize];
    if (pitch_iqr as f64) < gap_iqr as f64 * TEXTORD_FPIQR_RATIO
        && (pitch_iqr as f64) < bxh as f64 * TEXTORD_MAX_PITCH_IQR
        && (pitch as f64) < bxh as f64 * TEXTORD_WORDS_DEFAULT_MAXSPACE
    {
        r.pitch_decision = PitchType::MaybeFixed;
    } else {
        r.pitch_decision = PitchType::MaybeProp;
    }
    r.fixed_pitch = pitch;
    r.kern_size = gap_stats.ile(0.5) as f32;
    r.min_space = ((r.fixed_pitch + non_space) as i32) / 2;
    if r.min_space as f32 > r.fixed_pitch {
        r.min_space = r.fixed_pitch as i32;
    }
    r.max_nonspace = r.min_space;
    r.space_size = r.fixed_pitch;
    r.space_threshold = (r.max_nonspace + r.min_space) / 2;
    r.used_dm_model = used_dm_model;
    true
}

/// `fixed_pitch_row` (pitsync_linear_version & 3 == 2)
/// The part of `fixed_pitch_row` that does not modify the heap: the `tune_row_pitch` result.
struct TunedRow {
    pitch: f32,
    sp_sd: f32,
    mid_cuts: i16,
    cells: Vec<ICoord>,
    pitch_sd: f32,
}

fn tune_fixed_pitch_row(h: &Heap, row: u32) -> TunedRow {
    let (fp, fp_nonsp) = (
        h.rows[row as usize].fixed_pitch,
        h.rows[row as usize].fp_nonsp,
    );
    let non_space = if fp_nonsp > fp { fp } else { fp_nonsp };
    let mut pitch = fp;
    let mut sp_sd = 0f32;
    let mut mid_cuts = 0i16;
    let mut cells = h.rows[row as usize].char_cells.clone();
    let pitch_sd = tune_row_pitch(
        h,
        row,
        (fp + non_space * 3.0) / 4.0,
        &mut pitch,
        &mut sp_sd,
        &mut mid_cuts,
        &mut cells,
    );
    TunedRow {
        pitch,
        sp_sd,
        mid_cuts,
        cells,
        pitch_sd,
    }
}

/// `pre`: a previously (in parallel) computed tuning result; if absent it is computed here.
fn fixed_pitch_row(
    h: &mut Heap,
    row: u32,
    block: u32,
    _block_index: i32,
    pre: Option<TunedRow>,
) -> bool {
    let (fp, fp_nonsp) = (
        h.rows[row as usize].fixed_pitch,
        h.rows[row as usize].fp_nonsp,
    );
    let mut non_space = fp_nonsp;
    if non_space > fp {
        non_space = fp;
    }
    let pb_text = h.ocr.blocks[block as usize].is_text();
    if !pb_text {
        h.rows[row as usize].pitch_decision = PitchType::DefProp;
    } else {
        let _ = non_space;
        let TunedRow {
            pitch,
            sp_sd,
            mid_cuts,
            cells,
            pitch_sd,
        } = pre.unwrap_or_else(|| tune_fixed_pitch_row(h, row));
        let r = &mut h.rows[row as usize];
        r.char_cells = cells;
        r.fixed_pitch = pitch;
        let v = PITSYNC_LINEAR_VERSION & 3;
        let fpf = r.fixed_pitch as f64;
        if (pitch_sd as f64) < TEXTORD_WORDS_PITCHSD_THRESHOLD * fpf
            && (v < 3
                || (v >= 3
                    && (r.used_dm_model || sp_sd > 20.0 || (pitch_sd == 0.0 && sp_sd > 10.0))))
        {
            if (pitch_sd as f64) < TEXTORD_WORDS_DEF_FIXED * fpf
                && !r.all_caps
                && (v < 3 || sp_sd > 20.0)
            {
                r.pitch_decision = PitchType::DefFixed;
            } else {
                r.pitch_decision = PitchType::MaybeFixed;
            }
        } else if v < 3
            || sp_sd > 20.0
            || mid_cuts > 0
            || pitch_sd as f64 >= TEXTORD_WORDS_PITCHSD_THRESHOLD * fpf
        {
            if (pitch_sd as f64) < TEXTORD_WORDS_DEF_PROP * fpf {
                r.pitch_decision = PitchType::MaybeProp;
            } else {
                r.pitch_decision = PitchType::DefProp;
            }
        } else {
            r.pitch_decision = PitchType::Dunno;
        }
    }
    true
}

/// `count_pitch_stats`
fn count_pitch_stats(
    h: &Heap,
    row: u32,
    gap_stats: &mut Stats,
    pitch_stats: &mut Stats,
    initial_pitch: f32,
    min_space: f32,
    ignore_outsize: bool,
    split_outsize: bool,
    dm_gap: i32,
) -> bool {
    gap_stats.clear();
    pitch_stats.clear();
    let bl = h.rows[row as usize].blobs;
    let mut it = EIt::new(&h.bbl, bl);
    if it.empty(&h.bbl) {
        return false;
    }
    let mut prev_valid = false;
    let mut prev_centre = 0i32;
    let mut prev_right = 0i32;
    let mut joined_box = h.bb[it.data() as usize].bx;
    loop {
        it.forward(&h.bbl);
        let b = &h.bb[it.data() as usize];
        if !b.joined {
            let blob_box = b.bx;
            if (blob_box.l - joined_box.r < dm_gap && !it.at_first(&h.bbl))
                || b.cblob == super::elist::NIL
            {
                joined_box.add(&blob_box);
            } else {
                let blob_width = joined_box.width();
                let width_units: i32 = if split_outsize {
                    let mut wu = ((blob_width as f32 / initial_pitch) as f64 + 0.5).floor() as i32;
                    if wu < 1 {
                        wu = 1;
                    }
                    wu - 1
                } else if ignore_outsize {
                    let width = blob_width as f32 / initial_pitch;
                    if (width as f64) < 1.0 + WORDS_DEFAULT_FIXED_LIMIT
                        && (width as f64) > 1.0 - WORDS_DEFAULT_FIXED_LIMIT
                    {
                        0
                    } else {
                        -1
                    }
                } else {
                    0
                };
                // FMA: blob_width - width_units*initial_pitch fused
                let wuf = width_units as f32;
                let x_centre = (joined_box.l as f32
                    + (-wuf).fma_c(initial_pitch, blob_width as f32) * 0.5)
                    as i32;
                if prev_valid && width_units >= 0 {
                    gap_stats.add(joined_box.l - prev_right, 1);
                    pitch_stats.add(x_centre - prev_centre, 1);
                }
                prev_centre = wuf.fma_c(initial_pitch, x_centre as f32) as i32;
                prev_right = joined_box.r;
                prev_valid = ((blob_box.l - joined_box.r) as f32) < min_space;
                prev_valid = prev_valid && width_units >= 0;
                joined_box = blob_box;
            }
        }
        if it.at_first(&h.bbl) {
            break;
        }
    }
    gap_stats.get_total() >= 3
}

/// `tune_row_pitch` (textord_fast_pitch_test off)
fn tune_row_pitch(
    h: &Heap,
    row: u32,
    space_size: f32,
    initial_pitch: &mut f32,
    best_sp_sd: &mut f32,
    best_mid_cuts: &mut i16,
    best_cells: &mut Vec<ICoord>,
) -> f32 {
    let initial_sd = compute_pitch_sd(
        h,
        row,
        space_size,
        *initial_pitch,
        best_sp_sd,
        best_mid_cuts,
        best_cells,
        0,
        0,
    );
    let mut best_sd = initial_sd;
    let mut best_pitch = *initial_pitch;
    for dir in [1.0f32, -1.0] {
        for pd in 1..=TEXTORD_PITCH_RANGE {
            let mut sp_sd = 0f32;
            let mut mid_cuts = 0i16;
            let mut test_cells = Vec::new();
            let p = *initial_pitch + dir * pd as f32;
            let pitch_sd = compute_pitch_sd(
                h,
                row,
                space_size,
                p,
                &mut sp_sd,
                &mut mid_cuts,
                &mut test_cells,
                0,
                0,
            );
            if pitch_sd < best_sd {
                best_sd = pitch_sd;
                *best_mid_cuts = mid_cuts;
                *best_sp_sd = sp_sd;
                best_pitch = p;
                *best_cells = test_cells;
            }
            if pitch_sd > initial_sd {
                break;
            }
        }
    }
    *initial_pitch = best_pitch;
    best_sd
}

/// `compute_pitch_sd` -> `compute_pitch_sd2` (pitsync_linear_version & 3 > 1)
fn compute_pitch_sd(
    h: &Heap,
    row: u32,
    _space_size: f32,
    initial_pitch: f32,
    sp_sd: &mut f32,
    mid_cuts: &mut i16,
    row_cells: &mut Vec<ICoord>,
    start: i32,
    end: i32,
) -> f32 {
    let mut occupation = 0i16;
    let ws = compute_pitch_sd2(
        h,
        row,
        initial_pitch,
        &mut occupation,
        mid_cuts,
        row_cells,
        start,
        end,
    );
    *sp_sd = occupation as f32;
    ws
}

/// `compute_pitch_sd2`
fn compute_pitch_sd2(
    h: &Heap,
    row: u32,
    initial_pitch: f32,
    occupation: &mut i16,
    mid_cuts: &mut i16,
    row_cells: &mut Vec<ICoord>,
    start: i32,
    end: i32,
) -> f32 {
    *mid_cuts = 0;
    let r = &h.rows[row as usize];
    let mut it = EIt::new(&h.bbl, r.blobs);
    if it.empty(&h.bbl) {
        *occupation = 0;
        return initial_pitch * 10.0;
    }
    it.mark_cycle_pt();
    loop {
        h.box_next(&mut it);
        if it.cycled_list(&h.bbl) {
            break;
        }
    }
    let proj_scale = (r.xheight as f64 * TEXTORD_PROJECTION_SCALE) as f32;
    let (word_sync, segs) = check_pitch_sync2(
        h,
        &it,
        initial_pitch as i16 as i32,
        2,
        &r.projection,
        r.projection_left,
        r.projection_right,
        proj_scale,
        occupation,
        start,
        end,
    );
    for (i, s) in segs.iter().enumerate() {
        row_cells.push(ICoord::new(s.xpos as i16 as i32, 0));
        if i + 1 == segs.len() {
            *mid_cuts = s.mid_cuts;
        }
    }
    if *occupation > 0 {
        (word_sync / *occupation as f64).sqrt() as f32
    } else {
        initial_pitch * 10.0
    }
}

// ------------------------------------------------------------------ pithsync.cpp
#[derive(Clone, Copy, Default)]
struct FpCutPt {
    faked: bool,
    terminal: bool,
    fake_count: i16,
    region_index: i16,
    mid_cuts: i16,
    xpos: i32,
    back_balance: u32,
    fwd_balance: u32,
    /// previous (index), or -1
    pred: i32,
    mean_sum: f64,
    sq_sum: f64,
    cost: f64,
}

/// FPSEGPT summary
#[derive(Clone, Copy)]
pub struct SegPt {
    pub xpos: i32,
    pub mean_sum: f64,
    pub sq_sum: f64,
    pub mid_cuts: i16,
}

fn half_pitch_flag(pitch: i32) -> (i32, u32) {
    let hp = ((pitch as i16 / 2 - 1) as i32).clamp(0, 31);
    (hp, 1u32 << hp)
}

fn cut_setup(
    c: &mut [FpCutPt],
    origin: i32,
    proj: &Stats,
    zero_count: i32,
    pitch: i32,
    x: i32,
    offset: i32,
) {
    let (half_pitch, lead_flag) = half_pitch_flag(pitch);
    let i = (x - origin) as usize;
    let mut p = FpCutPt {
        pred: -1,
        mean_sum: 0.0,
        sq_sum: (offset * offset) as f64,
        xpos: x,
        ..Default::default()
    };
    p.cost = p.sq_sum;
    if x == origin {
        p.back_balance = 0;
        p.fwd_balance = 0;
        for ind in 0..=half_pitch {
            p.fwd_balance >>= 1;
            if proj.pile_count(ind) > zero_count {
                p.fwd_balance |= lead_flag;
            }
        }
    } else {
        let prev = c[i - 1];
        p.back_balance = prev.back_balance << 1;
        p.back_balance &= lead_flag.wrapping_add(lead_flag - 1);
        if proj.pile_count(x) > zero_count {
            p.back_balance |= 1;
        }
        p.fwd_balance = prev.fwd_balance >> 1;
        if proj.pile_count(x + half_pitch) > zero_count {
            p.fwd_balance |= lead_flag;
        }
    }
    c[i] = p;
}

fn balance_head(
    c: &[FpCutPt],
    i: usize,
    x: i32,
    proj: &Stats,
    zero_count: i32,
    pitch: i32,
) -> (u32, u32) {
    let (half_pitch, lead_flag) = half_pitch_flag(pitch);
    let prev = c[i - 1];
    let mut back = prev.back_balance << 1;
    back &= lead_flag.wrapping_add(lead_flag - 1);
    if proj.pile_count(x) > zero_count {
        back |= 1;
    }
    let mut fwd = prev.fwd_balance >> 1;
    if proj.pile_count(x + half_pitch) > zero_count {
        fwd |= lead_flag;
    }
    (back, fwd)
}

/// Cost of a candidate predecessor (the shared body of assign/assign_cheap)
#[inline(always)]
fn cut_cost(
    seg: &FpCutPt,
    x: i32,
    balance_count: i16,
    offset: i32,
    pitch: i32,
) -> (f64, f64, f64, i16) {
    let dist = x - seg.xpos;
    let r_index = seg.region_index + 1;
    let total = seg.mean_sum + dist as f64;
    let bc = (balance_count as i32 + offset) as i16 as i32;
    let sq_dist = (dist * dist) as f64 + seg.sq_sum + (bc * bc) as f64;
    let mean = total / r_index as f64;
    let mut factor = mean - pitch as f64;
    factor *= factor;
    // FMA: sq_dist / r_index - mean * mean fused
    factor += (-mean).fma_c(mean, sq_dist / r_index as f64);
    (factor, total, sq_dist, r_index)
}

/// `pile_count(v) <= zero_count` flags over the range [lo, lo + n), as bit arrays for the balance
/// count: `fw` bit i = z(lo + i), `rv` bit k = z(lo + n - 1 - k) (reverse order). Σ z(a+bi) ^ z(b-bi) becomes
/// the popcount of the XOR of the two windows.
struct ZeroFlags {
    lo: i32,
    n: usize,
    fw: Vec<u64>,
    rv: Vec<u64>,
    /// `(k as i16 as f64 * TEXTORD_BALANCE_FACTOR / projection_scale) as i16` in advance (k is small)
    bal: Vec<i32>,
}
impl ZeroFlags {
    fn new(proj: &Stats, zero_count: i32, lo: i32, hi: i32) -> ZeroFlags {
        let n = (hi - lo + 1).max(0) as usize;
        let words = n.div_ceil(64) + 1; // +1: window reads may carry into the next word
        let (mut fw, mut rv) = (vec![0u64; words], vec![0u64; words]);
        for i in 0..n {
            if proj.pile_count(lo + i as i32) <= zero_count {
                fw[i / 64] |= 1 << (i % 64);
                let k = n - 1 - i;
                rv[k / 64] |= 1 << (k % 64);
            }
        }
        ZeroFlags {
            lo,
            n,
            fw,
            rv,
            bal: Vec::new(),
        }
    }
    /// Table for balance scaling (k = 0..=kmax)
    fn with_balance(mut self, kmax: i32, projection_scale: f32) -> ZeroFlags {
        self.bal = (0..=kmax.max(0))
            .map(|k| Self::scale_balance(k, projection_scale))
            .collect();
        self
    }
    #[inline(always)]
    fn scale_balance(k: i32, projection_scale: f32) -> i32 {
        (k as i16 as f64 * TEXTORD_BALANCE_FACTOR / projection_scale as f64) as i16 as i32
    }
    #[inline(always)]
    fn balance(&self, k: i32, projection_scale: f32) -> i32 {
        match self.bal.get(k as usize) {
            Some(&v) if k >= 0 => v,
            _ => Self::scale_balance(k, projection_scale),
        }
    }
    /// The 64-bit window of `v` starting at bit `off`. While `off < n` it is always valid thanks to the
    /// `w + 1` padding word; branchless (at `s = 0` the upper word's contribution is zeroed by `<< 1 << 63`).
    #[inline(always)]
    fn win(v: &[u64], off: usize) -> u64 {
        let (w, s) = (off / 64, (off % 64) as u32);
        (v[w] >> s) | ((v[w + 1] << 1) << (63 - s))
    }
    /// Σ_{bi < m} z(a + bi) ^ z(b - bi); positions outside the range come directly from `proj`.
    #[inline(always)]
    fn xor_count(&self, a: i32, b: i32, m: i32, proj: &Stats, zero_count: i32) -> i32 {
        let (i0, j0) = (a - self.lo, b - self.lo);
        if m > 0
            && i0 >= 0
            && j0 - m + 1 >= 0
            && ((i0 + m) as usize) <= self.n
            && (j0 as usize) < self.n
        {
            let (i0, m) = (i0 as usize, m as usize);
            let c0 = self.n - 1 - j0 as usize; // position of b in the reversed array
            if m <= 64 {
                let mask = u64::MAX >> (64 - m);
                return ((Self::win(&self.fw, i0) ^ Self::win(&self.rv, c0)) & mask).count_ones()
                    as i32;
            }
            let mut total = 0u32;
            let mut k = 0;
            while k < m {
                let len = (m - k).min(64);
                let mask = if len == 64 {
                    u64::MAX
                } else {
                    (1u64 << len) - 1
                };
                total += ((Self::win(&self.fw, i0 + k) ^ Self::win(&self.rv, c0 + k)) & mask)
                    .count_ones();
                k += 64;
            }
            return total as i32;
        }
        let z = |v: i32| (proj.pile_count(v) <= zero_count) as i32;
        (0..m.max(0)).map(|bi| z(a + bi) ^ z(b - bi)).sum()
    }
}

#[allow(clippy::too_many_arguments)]
fn cut_assign(
    c: &mut [FpCutPt],
    origin: i32,
    x: i32,
    faking: bool,
    mid_cut: bool,
    offset: i32,
    proj: &Stats,
    zf: &ZeroFlags,
    projection_scale: f32,
    zero_count: i32,
    pitch: i32,
    pitch_error: i32,
) {
    let i = (x - origin) as usize;
    let (back, fwd) = balance_head(c, i, x, proj, zero_count, pitch);
    let mut p = FpCutPt {
        back_balance: back,
        fwd_balance: fwd,
        xpos: x,
        cost: f32::MAX as f64,
        pred: -1,
        faked: faking,
        terminal: false,
        region_index: 0,
        fake_count: i16::MAX,
        ..Default::default()
    };
    // candidate predecessors: [x - pitch - pitch_error, x - pitch + pitch_error] ∩ [origin, ...). In the selection only
    // (cost, fake count, candidate) is tracked (branchless); since on every acceptance all fields are written together,
    // the last accepted candidate's fields are recomputed at the end (same operations -> same values).
    let bal = |index: i32| -> i16 {
        if TEXTORD_BALANCE_FACTOR > 0.0 {
            // bi = 0, 1, ... (index + bi < x - bi): m = ceil((x - index) / 2) steps
            zf.balance(
                zf.xor_count(index, x, (x - index + 1) / 2, proj, zero_count),
                projection_scale,
            ) as i16
        } else {
            0
        }
    };
    let (mut cost, mut fake, mut best) = (p.cost, p.fake_count as i32, i32::MIN);
    for index in (x - pitch - pitch_error).max(origin)..=x - pitch + pitch_error {
        let seg = &c[(index - origin) as usize];
        if !seg.terminal && seg.fake_count < i16::MAX {
            let factor = cut_cost(seg, x, bal(index), offset, pitch).0;
            let fk = seg.fake_count as i32 + faking as i32;
            let take = factor < cost && fk <= fake;
            cost = if take { factor } else { cost };
            fake = if take { fk } else { fake };
            best = if take { index } else { best };
        }
    }
    if best != i32::MIN {
        let seg = &c[(best - origin) as usize];
        let (factor, total, sq_dist, r_index) = cut_cost(seg, x, bal(best), offset, pitch);
        p.cost = factor;
        p.pred = best - origin;
        p.mean_sum = total;
        p.sq_sum = sq_dist;
        p.fake_count = seg.fake_count + faking as i16;
        p.mid_cuts = seg.mid_cuts + mid_cut as i16;
        p.region_index = r_index;
    }
    c[i] = p;
}

fn cut_assign_cheap(
    c: &mut [FpCutPt],
    origin: i32,
    x: i32,
    faking: bool,
    mid_cut: bool,
    offset: i32,
    proj: &Stats,
    projection_scale: f32,
    zero_count: i32,
    pitch: i32,
) {
    let i = (x - origin) as usize;
    let (back, fwd) = balance_head(c, i, x, proj, zero_count, pitch);
    let mut p = FpCutPt {
        back_balance: back,
        fwd_balance: fwd,
        xpos: x,
        cost: f32::MAX as f64,
        pred: -1,
        faked: faking,
        terminal: false,
        region_index: 0,
        fake_count: i16::MAX,
        ..Default::default()
    };
    let index = x - pitch;
    if index >= origin {
        let seg = c[(index - origin) as usize];
        if !seg.terminal && seg.fake_count < i16::MAX {
            let mut balance_count: i32 = 0;
            if TEXTORD_BALANCE_FACTOR > 0.0 {
                let mut lf = back ^ seg.fwd_balance;
                while lf != 0 {
                    balance_count += 1;
                    lf &= lf - 1;
                }
                balance_count = (balance_count as f64 * TEXTORD_BALANCE_FACTOR
                    / projection_scale as f64) as i16 as i32;
            }
            let (factor, total, sq_dist, r_index) =
                cut_cost(&seg, x, balance_count as i16, offset, pitch);
            p.cost = factor;
            p.pred = index - origin;
            p.mean_sum = total;
            p.sq_sum = sq_dist;
            p.fake_count = seg.fake_count + faking as i16;
            p.mid_cuts = seg.mid_cuts + mid_cut as i16;
            p.region_index = r_index;
        }
    }
    c[i] = p;
}

/// `check_pitch_sync2` (version >= 4: `check_pitch_sync3`). Returns: (value, segment points left to right).
fn check_pitch_sync2(
    h: &Heap,
    blob_it: &EIt,
    pitch: i32,
    pitch_error: i32,
    proj: &Stats,
    projection_left: i32,
    projection_right: i32,
    projection_scale: f32,
    occupation: &mut i16,
    start: i32,
    end: i32,
) -> (f64, Vec<SegPt>) {
    let mut pitch = pitch;
    let mut pitch_error = pitch_error;
    if pitch < 3 {
        pitch = 3;
    }
    if (pitch - 3) / 2 < pitch_error {
        pitch_error = (pitch - 3) / 2;
    }
    let mut this_it = *blob_it;
    let _ = h.box_next(&mut this_it);
    check_pitch_sync3(
        projection_left,
        projection_right,
        0,
        pitch,
        pitch_error,
        proj,
        projection_scale,
        occupation,
        start,
        end,
    )
}

/// `check_pitch_sync3`
fn check_pitch_sync3(
    projection_left: i32,
    projection_right: i32,
    zero_count: i32,
    pitch: i32,
    pitch_error: i32,
    proj: &Stats,
    projection_scale: f32,
    occupation_count: &mut i16,
    start: i32,
    end: i32,
) -> (f64, Vec<SegPt>) {
    let mut pitch = pitch;
    let mut pitch_error = pitch_error;
    let end = (end - start) % pitch.max(1);
    if pitch < 3 {
        pitch = 3;
    }
    if (pitch - 3) / 2 < pitch_error {
        pitch_error = (pitch - 3) / 2;
    }
    let zero_offset = (pitch as f64 * PITSYNC_JOINED_EDGE) as i16 as i32;
    let mut left_edge = projection_left;
    while proj.pile_count(left_edge) == 0 && left_edge < projection_right {
        left_edge += 1;
    }
    let mut right_edge = projection_right;
    while proj.pile_count(right_edge) == 0 && right_edge > left_edge {
        right_edge -= 1;
    }
    let origin = left_edge - pitch;
    // balance count at most ceil((pitch + pitch_error) / 2)
    let zf = ZeroFlags::new(proj, zero_count, origin, right_edge + pitch)
        .with_balance((pitch + pitch_error + 1) / 2 + 1, projection_scale);
    let mut c = vec![FpCutPt::default(); (right_edge - left_edge + pitch * 2 + 1) as usize];
    let mut mins = vec![false; (pitch_error * 2 + 1) as usize];
    // local_min queries over x - pitch_error .. right_edge: precomputed table
    let (lm_lo, lm_hi) = (left_edge - pitch_error - 1, right_edge + pitch_error + 1);
    let lm_tab = proj.local_min_table(lm_lo, lm_hi);
    let local_min = |v: i32| {
        if v >= lm_lo && v <= lm_hi {
            lm_tab[(v - lm_lo) as usize]
        } else {
            proj.local_min(v)
        }
    };
    let mut x = origin;
    while x < left_edge {
        cut_setup(&mut c, origin, proj, zero_count, pitch, x, 0);
        x += 1;
    }
    let mut prev_zero = left_edge - 1;
    for offset in 0..=pitch_error {
        cut_setup(&mut c, origin, proj, zero_count, pitch, x, offset);
        x += 1;
    }
    let mut minindex = 0usize;
    for offset in -pitch_error..pitch_error {
        mins[minindex] = local_min(x + offset);
        minindex += 1;
    }
    let mut next_zero = x + zero_offset + 1;
    let mut off = next_zero - 1;
    while off >= x {
        if proj.pile_count(off) <= zero_count {
            next_zero = off;
            break;
        }
        off -= 1;
    }
    while x < right_edge - pitch_error {
        mins[minindex] = local_min(x + pitch_error);
        minindex += 1;
        if minindex > (pitch_error * 2) as usize {
            minindex = 0;
        }
        let mut faking = false;
        let mut mid_cut = false;
        let mut offset = 0i32;
        if proj.pile_count(x) <= zero_count {
            prev_zero = x;
        } else {
            offset = 1;
            while offset <= pitch_error {
                if proj.pile_count(x + offset) <= zero_count
                    || proj.pile_count(x - offset) <= zero_count
                {
                    break;
                }
                offset += 1;
            }
        }
        if offset > pitch_error {
            if x - prev_zero > zero_offset && next_zero - x > zero_offset {
                offset = 0;
                while offset <= pitch_error {
                    let mut ti = minindex as i32 + pitch_error + offset;
                    if ti > pitch_error * 2 {
                        ti -= pitch_error * 2 + 1;
                    }
                    if mins[ti as usize] {
                        break;
                    }
                    let mut ti = minindex as i32 + pitch_error - offset;
                    if ti > pitch_error * 2 {
                        ti -= pitch_error * 2 + 1;
                    }
                    if mins[ti as usize] {
                        break;
                    }
                    offset += 1;
                }
            }
            if offset > pitch_error {
                offset = proj.pile_count(x) as i16 as i32;
                faking = true;
            } else {
                let po = (proj.pile_count(x) as f32 / projection_scale) as i16 as i32;
                if po > offset {
                    offset = po;
                }
                mid_cut = true;
            }
        }
        // textord_fast_pitch_test off: always full assign
        let _ = end;
        cut_assign(
            &mut c,
            origin,
            x,
            faking,
            mid_cut,
            offset as i16 as i32,
            proj,
            &zf,
            projection_scale,
            zero_count,
            pitch,
            pitch_error,
        );
        x += 1;
        if next_zero < x || next_zero == x + zero_offset {
            next_zero = x + zero_offset + 1;
        }
        if proj.pile_count(x + zero_offset) <= zero_count {
            next_zero = x + zero_offset;
        }
    }
    let mut best_fake = i16::MAX as i32;
    let mut best_cost = i32::MAX as f64;
    let mut best_count = i16::MAX as i32;
    let (mut best_left_x, mut best_right_x) = (0i32, 0i32);
    while x < right_edge + pitch {
        let offset = if x < right_edge { right_edge - x } else { 0 };
        cut_assign(
            &mut c,
            origin,
            x,
            false,
            false,
            offset,
            proj,
            &zf,
            projection_scale,
            zero_count,
            pitch,
            pitch_error,
        );
        let i = (x - origin) as usize;
        c[i].terminal = true;
        let p = c[i];
        if p.region_index as i32 + p.fake_count as i32 <= best_count + best_fake {
            if (p.fake_count as i32) < best_fake
                || (p.fake_count as i32 == best_fake && p.cost < best_cost)
            {
                best_fake = p.fake_count as i32;
                best_cost = p.cost;
                best_left_x = x;
                best_right_x = x;
                best_count = p.region_index as i32;
            } else if p.fake_count as i32 == best_fake
                && x == best_right_x + 1
                && p.cost == best_cost
            {
                best_right_x = x;
            }
        }
        x += 1;
    }
    let mut best_end = (best_left_x + best_right_x) / 2 - origin;
    *occupation_count = -1;
    let mut segs = Vec::new();
    loop {
        let be = c[best_end as usize];
        let mut xx = be.xpos - pitch + pitch_error;
        while xx < be.xpos - pitch_error && proj.pile_count(xx) == 0 {
            xx += 1;
        }
        if xx < be.xpos - pitch_error {
            *occupation_count += 1;
        }
        segs.push(SegPt {
            xpos: be.xpos,
            mean_sum: be.mean_sum,
            sq_sum: be.sq_sum,
            mid_cuts: be.mid_cuts,
        });
        best_end = be.pred;
        if best_end < 0 {
            break;
        }
    }
    segs.reverse();
    let last = *segs.last().unwrap();
    let mut mean_sum = last.mean_sum;
    mean_sum = mean_sum * mean_sum / best_count as f64;
    (last.sq_sum - mean_sum, segs)
}

// ------------------------------------------------------------------ find_repeated_chars
/// `find_repeated_chars`: W_REP_CHAR words from runs of leader blobs (TO_ROW::rep_words).
pub fn find_repeated_chars(h: &mut Heap, tb: u32) {
    let blk = h.to_blocks[tb as usize].block;
    if !h.ocr.blocks[blk as usize].is_text() {
        return;
    }
    let rl = h.to_blocks[tb as usize].rows;
    if h.rowl.empty(rl) {
        return;
    }
    for row in h.rowl.ids(rl) {
        let bl = h.rows[row as usize].blobs;
        let mut box_it = EIt::new(&h.bbl, bl);
        if box_it.empty(&h.bbl) {
            continue;
        }
        if !h.rows[row as usize].rep_chars_marked() {
            mark_repeated_chars(h, row);
        }
        if h.rows[row as usize].num_repeated_sets == 0 {
            continue;
        }
        loop {
            let d = box_it.data();
            if h.bb[d as usize].repeated_set != 0 && !h.bb[d as usize].joined {
                let mut blobcount = 1;
                let rs = h.bb[d as usize].repeated_set;
                let mut search_it = box_it;
                search_it.forward(&h.bbl);
                while !search_it.at_first(&h.bbl)
                    && h.bb[search_it.data() as usize].repeated_set == rs
                {
                    blobcount += 1;
                    search_it.forward(&h.bbl);
                }
                let at_first = box_it.at_first(&h.bbl);
                let word = make_real_word(h, &mut box_it, blobcount, at_first, 1);
                h.ocr.werds[word as usize].set_flag(W_REP_CHAR, true);
                h.ocr.werds[word as usize].set_flag(W_DONT_CHOP, true);
                h.rows[row as usize].rep_words.push(word);
            } else {
                box_it.forward(&h.bbl);
            }
            if box_it.at_first(&h.bbl) {
                break;
            }
        }
    }
}
