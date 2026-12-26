// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/tordmain.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! tordmain.cpp port: `find_components` (`extract_edges` + `assign_blobs_to_blocks2` + `filter_blobs`),
//! `filter_noise_blobs`, `cleanup_blocks` (`clean_noise_from_row`, `clean_noise_from_words`,
//! `clean_small_noise_from_words`, `tweak_row_baseline`).
#![allow(dead_code)]

use super::blobbox::{
    Heap, K_ASCENDER_FRACTION, K_DESCENDER_FRACTION, K_XHEIGHT_CAP_RATIO, K_XHEIGHT_FRACTION,
};
use super::elist::{EIt, NIL};
use super::geom::{Stats, TBox};
use super::lparams::LayoutParams;
use super::ocr::{W_DONT_CHOP, W_FUZZY_NON, W_REP_CHAR};
use super::outline::{self, Bitmap};

const MAX_NEAREST_DIST: i32 = 600;
pub const TEXTORD_NOISE_AREA_RATIO: f64 = 0.7;
pub const TEXTORD_INITIALX_ILE: f64 = 0.75;
pub const TEXTORD_INITIALASC_ILE: f64 = 0.90;
pub const TEXTORD_WIDTH_LIMIT: f64 = 8.0;
pub const TEXTORD_MIN_LINESIZE: f64 = 1.25;
pub const TEXTORD_EXCESS_BLOBSIZE: f64 = 1.3;
// noise parameters (textord.cpp)
const TEXTORD_NOISE_SIZEFRACTION: i32 = 10;
const TEXTORD_NOISE_TRANSLIMIT: i32 = 16;
const TEXTORD_NOISE_SXFRACT: f64 = 0.4;
const TEXTORD_NOISE_HFRACT: f64 = 1.0 / 64.0;
const TEXTORD_NOISE_SNCOUNT: i32 = 1;
const TEXTORD_BLSHIFT_MAXSHIFT: f64 = 0.0;
const TEXTORD_BLSHIFT_XFRACTION: f64 = 9.99;

/// `find_components` (whole page block): block, TO_BLOCK and size-classified blob lists from a binary image.
/// Returns: (BLOCK id, TO_BLOCK id). If `stroke_widths` is true, `SetBlobStrokeWidth` is computed.
pub fn find_components(bin: &Bitmap, stroke_widths: bool) -> (Heap, u32, u32) {
    find_components_lp(bin, stroke_widths, &LayoutParams::default())
}

/// [`find_components`] with the language configuration's page layout parameters (`edges_*`,
/// `textord_max_noise_size`); `lp` is copied into the heap (`Heap::lp`).
pub fn find_components_lp(
    bin: &Bitmap,
    stroke_widths: bool,
    lp: &LayoutParams,
) -> (Heap, u32, u32) {
    let mut ols = outline::Outlines::new();
    let edges = outline::block_edges(bin);
    let (good, bad) = outline::outlines_to_blobs_p(edges, bin.w, bin.h, &mut ols, &lp.edges);
    let mut h = Heap::new(ols, bin.w, bin.h);
    h.lp = lp.clone();
    let block = h.new_block(TBox::new(0, 0, bin.w, bin.h));
    // BLOCK blob_list / reject_blobs
    let (bl, rl) = (
        h.ocr.blocks[block as usize].blob_list,
        h.ocr.blocks[block as usize].reject_blobs,
    );
    for cb in good {
        let id = h.add_cblob(cb);
        h.cbl.push_back(bl, id);
    }
    for cb in bad {
        let id = h.add_cblob(cb);
        h.cbl.push_back(rl, id);
    }
    // assign_blobs_to_blocks2
    let tb = h.new_to_block(block);
    let (tblobs, tnoise) = (
        h.to_blocks[tb as usize].blobs,
        h.to_blocks[tb as usize].noise_blobs,
    );
    let mut made = Vec::new();
    for (src, dst) in [(bl, tblobs), (rl, tnoise)] {
        let mut it = EIt::new(&h.cbl, src);
        let mut out = EIt::new(&h.bbl, dst);
        it.mark_cycle_pt();
        while !it.cycled_list(&h.cbl) {
            let cb = it.extract(&mut h.cbl);
            let nb = h.new_bbox(cb);
            h.bb[nb as usize].owns_cblob = true;
            made.push(nb);
            out.add_after_then_move(&mut h.bbl, nb);
            it.forward(&h.cbl);
        }
    }
    if stroke_widths {
        // SetBlobStrokeWidth only reads the blob's box and the image: blobs are independent ->
        // computed in parallel, written in the original order (same result).
        let boxes: Vec<TBox> = made.iter().map(|&b| h.bb[b as usize].bx).collect();
        let sw = super::par::map(&boxes, 64, |&bx| super::strokew::blob_stroke_width(bx, bin));
        for (&b, (hw, vw)) in made.iter().zip(sw) {
            h.bb[b as usize].horz_stroke_width = hw;
            h.bb[b as usize].vert_stroke_width = vw;
        }
    }
    filter_blobs(&mut h, tb);
    (h, block, tb)
}

/// `Textord::filter_blobs` (single TO_BLOCK)
pub fn filter_blobs(h: &mut Heap, tb: u32) {
    let mut line_size = filter_noise_blobs(h, tb);
    if line_size == 0.0 {
        line_size = 1.0;
    }
    let b = &mut h.to_blocks[tb as usize];
    b.line_size = line_size;
    b.line_spacing = (b.line_size as f64
        * (K_DESCENDER_FRACTION + K_XHEIGHT_FRACTION + 2.0 * K_ASCENDER_FRACTION)
        / K_XHEIGHT_FRACTION) as f32;
    b.line_size = (b.line_size as f64 * TEXTORD_MIN_LINESIZE) as f32;
    b.max_blob_size = (b.line_size as f64 * TEXTORD_EXCESS_BLOBSIZE) as f32;
}

/// `Textord::filter_noise_blobs`
pub fn filter_noise_blobs(h: &mut Heap, tb: u32) -> f32 {
    let b = &h.to_blocks[tb as usize];
    let (src, noise, small, large) = (b.blobs, b.noise_blobs, b.small_blobs, b.large_blobs);
    let mut src_it = EIt::new(&h.bbl, src);
    let mut noise_it = EIt::new(&h.bbl, noise);
    let mut small_it = EIt::new(&h.bbl, small);
    let mut large_it = EIt::new(&h.bbl, large);
    let mut size_stats = Stats::new(0, MAX_NEAREST_DIST - 1);
    src_it.mark_cycle_pt();
    while !src_it.cycled_list(&h.bbl) {
        let id = src_it.data();
        let bx = h.bb[id as usize].bx;
        if bx.height() < h.lp.textord_max_noise_size {
            let e = src_it.extract(&mut h.bbl);
            noise_it.add_after_then_move(&mut h.bbl, e);
        } else if h.bb[id as usize].area as f64
            >= (bx.height() * bx.width()) as f64 * TEXTORD_NOISE_AREA_RATIO
        {
            let e = src_it.extract(&mut h.bbl);
            small_it.add_after_then_move(&mut h.bbl, e);
        }
        src_it.forward(&h.bbl);
    }
    src_it.mark_cycle_pt();
    while !src_it.cycled_list(&h.bbl) {
        size_stats.add(h.bb[src_it.data() as usize].bx.height(), 1);
        src_it.forward(&h.bbl);
    }
    let mut initial_x = size_stats.ile(TEXTORD_INITIALX_ILE) as f32;
    let max_y = (initial_x as f64
        * (K_DESCENDER_FRACTION + K_XHEIGHT_FRACTION + 2.0 * K_ASCENDER_FRACTION)
        / K_XHEIGHT_FRACTION)
        .ceil() as f32;
    let min_y = (initial_x / 2.0).floor();
    let max_x = (initial_x as f64 * TEXTORD_WIDTH_LIMIT).ceil() as f32;
    small_it.move_to_first(&h.bbl);
    small_it.mark_cycle_pt();
    while !small_it.cycled_list(&h.bbl) {
        let height = h.bb[small_it.data() as usize].bx.height() as i16 as f32;
        if height > max_y {
            let e = small_it.extract(&mut h.bbl);
            large_it.add_after_then_move(&mut h.bbl, e);
        } else if height >= min_y {
            let e = small_it.extract(&mut h.bbl);
            src_it.add_after_then_move(&mut h.bbl, e);
        }
        small_it.forward(&h.bbl);
    }
    size_stats.clear();
    src_it.mark_cycle_pt();
    while !src_it.cycled_list(&h.bbl) {
        let bx = h.bb[src_it.data() as usize].bx;
        let (height, width) = (bx.height() as f32, bx.width() as f32);
        if height < min_y {
            let e = src_it.extract(&mut h.bbl);
            small_it.add_after_then_move(&mut h.bbl, e);
        } else if height > max_y || width > max_x {
            let e = src_it.extract(&mut h.bbl);
            large_it.add_after_then_move(&mut h.bbl, e);
        } else {
            size_stats.add(height as i32, 1);
        }
        src_it.forward(&h.bbl);
    }
    let mut max_height = size_stats.ile(TEXTORD_INITIALASC_ILE) as f32;
    max_height = (max_height as f64 * K_XHEIGHT_CAP_RATIO) as f32;
    if max_height > initial_x {
        initial_x = max_height;
    }
    initial_x
}

// ------------------------------------------------------------------ cleanup_blocks
/// `Textord::cleanup_blocks` (single block; text blocks). Returns: true if the block became empty (must be deleted).
pub fn cleanup_block(h: &mut Heap, block: u32, clean_noise: bool) -> bool {
    if !h.ocr.blocks[block as usize].is_text() {
        cleanup_nontext_block(h, block);
        return false;
    }
    if clean_noise {
        let rl = h.ocr.blocks[block as usize].rows;
        let mut it = EIt::new(&h.ocr.rowl, rl);
        it.mark_cycle_pt();
        while !it.cycled_list(&h.ocr.rowl) {
            let row = it.data();
            clean_small_noise_from_words(h, row);
            let wl = h.ocr.rows[row as usize].words;
            if (!h.ocr.werdl.empty(wl) && clean_noise_from_row(h, row)) || h.ocr.werdl.empty(wl) {
                it.extract(&mut h.ocr.rowl);
            } else {
                if h.lp.textord_noise_rejwords {
                    clean_noise_from_words(h, row);
                }
                if TEXTORD_BLSHIFT_MAXSHIFT >= 0.0 {
                    tweak_row_baseline(h, row, TEXTORD_BLSHIFT_MAXSHIFT, TEXTORD_BLSHIFT_XFRACTION);
                }
            }
            it.forward(&h.ocr.rowl);
        }
    }
    h.ocr.rowl.empty(h.ocr.blocks[block as usize].rows)
}

/// `Textord::cleanup_blocks` over `blocks` (BLOCK_LIST order): for each block whether it became empty.
///
/// Same result as [`cleanup_block`] block by block: the per-row steps only touch the row's own words,
/// blobs and outlines, so (1) the small-noise cleaning of every row is done first, (2) the read-only noise
/// counts of all rows are computed in parallel, (3) the row removals, word noise cleaning (the only
/// allocating step, in the original row order) and baseline tweaks follow in order.
pub fn cleanup_blocks(h: &mut Heap, blocks: &[u32], clean_noise: bool) -> Vec<bool> {
    // rows of the text blocks, in order
    let text_rows: Vec<Vec<u32>> = blocks
        .iter()
        .map(|&b| {
            if clean_noise && h.ocr.blocks[b as usize].is_text() {
                h.ocr.rowl.ids(h.ocr.blocks[b as usize].rows)
            } else {
                Vec::new()
            }
        })
        .collect();
    for rows in &text_rows {
        for &row in rows {
            clean_small_noise_from_words(h, row);
        }
    }
    let all: Vec<u32> = text_rows.iter().flatten().copied().collect();
    let hr: &Heap = h;
    let plans = super::par::map(&all, 16, |&row| row_noise_plan(hr, row));
    let mut plans = plans.into_iter();
    let mut out = Vec::with_capacity(blocks.len());
    for (&block, rows) in blocks.iter().zip(&text_rows) {
        if !h.ocr.blocks[block as usize].is_text() {
            cleanup_nontext_block(h, block);
            out.push(false);
            continue;
        }
        if clean_noise {
            let rl = h.ocr.blocks[block as usize].rows;
            let mut it = EIt::new(&h.ocr.rowl, rl);
            it.mark_cycle_pt();
            let mut k = 0;
            while !it.cycled_list(&h.ocr.rowl) {
                let row = it.data();
                debug_assert_eq!(row, rows[k]);
                k += 1;
                let plan = plans.next().expect("one plan per row");
                match plan {
                    None => {
                        it.extract(&mut h.ocr.rowl);
                    }
                    Some(clean_words) => {
                        if h.lp.textord_noise_rejwords {
                            apply_clean_noise_from_words(h, row, &clean_words);
                        }
                        if TEXTORD_BLSHIFT_MAXSHIFT >= 0.0 {
                            tweak_row_baseline(
                                h,
                                row,
                                TEXTORD_BLSHIFT_MAXSHIFT,
                                TEXTORD_BLSHIFT_XFRACTION,
                            );
                        }
                    }
                }
                it.forward(&h.ocr.rowl);
            }
        }
        out.push(h.ocr.rowl.empty(h.ocr.blocks[block as usize].rows));
    }
    out
}

/// The read-only part of a row's `cleanup_blocks` step (after its small-noise cleaning): None = the row
/// is removed (no words, or `clean_noise_from_row`); otherwise the words `clean_noise_from_words` cleans.
fn row_noise_plan(h: &Heap, row: u32) -> Option<Vec<u32>> {
    let wl = h.ocr.rows[row as usize].words;
    if h.ocr.werdl.empty(wl) || clean_noise_from_row(h, row) {
        return None;
    }
    Some(if h.lp.textord_noise_rejwords {
        noisy_words(h, row)
    } else {
        Vec::new()
    })
}

/// `Textord::cleanup_nontext_block`
pub fn cleanup_nontext_block(h: &mut Heap, block: u32) {
    let rl = h.ocr.blocks[block as usize].rows;
    if h.ocr.rowl.empty(rl) {
        let bx = h.ocr.blocks[block as usize].bx;
        let height = bx.height() as f32;
        let r = super::ocr::Row {
            kerning: 0,
            spacing: 1,
            xheight: height / 2.0,
            ascrise: height / 4.0,
            descdrop: height / 4.0,
            bodysize: 0.0,
            baseline: super::geom::QSpline::from_coeffs(&[bx.l, bx.r], &[(0.0, 0.0, bx.b as f64)]),
            bound_box: TBox::NULL,
            words: NIL,
            has_drop_cap: false,
            lmargin: 0,
            rmargin: 0,
            para: NIL,
        };
        let id = h.push_ocr_row(r);
        let mut it = EIt::new(&h.ocr.rowl, rl);
        it.add_after_then_move(&mut h.ocr.rowl, id);
    }
    let singleton = h.ocr.rowl.singleton(rl);
    for row in h.ocr.rowl.ids(rl) {
        let wl = h.ocr.rows[row as usize].words;
        if h.ocr.werdl.empty(wl) {
            let bx = if singleton {
                h.ocr.blocks[block as usize].bx
            } else {
                h.ocr.rows[row as usize].bound_box
            };
            let fb = h.ols.fake_blob(bx);
            let cb = h.add_cblob(fb);
            let tmp = h.cbl.new_list();
            h.cbl.push_back(tmp, cb);
            let w = h.new_werd(tmp, 0);
            let mut wit = EIt::new(&h.ocr.werdl, wl);
            wit.add_after_then_move(&mut h.ocr.werdl, w);
        }
        h.recalc_row_box(row);
    }
}

/// Line/word noise counting (shared loop of clean_noise_from_row / clean_noise_from_words).
/// Returns: (dot_count, norm_count, super_norm_count) per word.
fn word_noise_counts(
    h: &Heap,
    w: u32,
    xh: f32,
    first_word: bool,
    words_mode: bool,
) -> (i32, i32, i32) {
    let (sizelimit, syfract) = (h.lp.textord_noise_sizelimit, h.lp.textord_noise_syfract);
    let (mut dot, mut norm, mut superc) = (0i32, 0i32, 0i32);
    let werd = &h.ocr.werds[w as usize];
    let dont_chop = werd.flag(W_DONT_CHOP);
    let blobs = h.cbl.ids(werd.cblobs);
    for (bi, &cb) in blobs.iter().enumerate() {
        if !dont_chop {
            for o in h.cblob_outlines(cb) {
                let ol = h.ols.get(o);
                let bb = ol.bx;
                let size = if bb.width() > bb.height() {
                    bb.width()
                } else {
                    bb.height()
                };
                if (size as f64) < sizelimit * xh as f64 {
                    dot += 1;
                }
                if !h.ols.links.empty(ol.children)
                    && (bb.height() as f64) < (1.0 + syfract) * xh as f64
                    && (bb.height() as f64) > (1.0 - syfract) * xh as f64
                    && (bb.width() as f64) < (1.0 + TEXTORD_NOISE_SXFRACT) * xh as f64
                    && (bb.width() as f64) > (1.0 - TEXTORD_NOISE_SXFRACT) * xh as f64
                {
                    if words_mode {
                        norm += 1;
                    } else {
                        superc += 1;
                    }
                }
            }
        } else if words_mode {
            norm += 1;
        } else {
            superc += 1;
        }
        let bb = h.cblob_box(cb);
        let size = if bb.width() > bb.height() {
            bb.width()
        } else {
            bb.height()
        };
        if size as f64 >= sizelimit * xh as f64 && (size as f32) < xh * 2.0 {
            let thr = size / TEXTORD_NOISE_SIZEFRACTION;
            let tc = h.ols.blob_count_transitions(&h.cblobs[cb as usize], thr);
            if tc < TEXTORD_NOISE_TRANSLIMIT {
                norm += 1;
            }
        } else if bb.height() as f32 > xh * 2.0 && (!first_word || bi != 0) {
            dot += 2;
        } else if bb.height() as f64 >= sizelimit * xh as f64
            && (bb.height() as f32) < xh * 2.0
            && (bb.width() as f64) < xh as f64 * TEXTORD_WIDTH_LIMIT
            && (h.cblob_area(cb) as f64)
                < (bb.width() as f64 * bb.height() as f64) * TEXTORD_NOISE_AREA_RATIO
        {
            // Cursive joined words (e.g. Arabic/Syriac) can be wider than 2 * xh while
            // staying within normal letter height, non-solid fill, and stroke complexity.
            // Check per-wide-outline fill (for letter-height wide outlines) and vertical
            // transitions too, because merging a dot into a solid bar dilutes the cblob
            // fill ratio and `size / 10` scales by width and misses dense vertical teeth
            // on wide smudges.
            let thr = size / TEXTORD_NOISE_SIZEFRACTION;
            let tc = h.ols.blob_count_transitions(&h.cblobs[cb as usize], thr);
            let wide_outlines_ok = h.cblob_outlines(cb).into_iter().all(|o| {
                let ol = h.ols.get(o);
                let ob = ol.bx;
                if (ob.width() as f32) < xh * 2.0 {
                    return true;
                }
                let non_solid = (ob.height() as f64) < sizelimit * xh as f64
                    || (h.ols.area(o) as f64)
                        < (ob.width() as f64 * ob.height() as f64) * TEXTORD_NOISE_AREA_RATIO;
                let vert_thr = (ob.height() / TEXTORD_NOISE_SIZEFRACTION).max(1);
                non_solid && ol.count_transitions(vert_thr) < TEXTORD_NOISE_TRANSLIMIT
            });
            if tc < TEXTORD_NOISE_TRANSLIMIT && wide_outlines_ok {
                norm += 1;
            }
        }
    }
    (dot, norm, superc)
}

/// `Textord::clean_noise_from_row`
pub fn clean_noise_from_row(h: &Heap, row: u32) -> bool {
    let xh = h.ocr.rows[row as usize].xheight;
    let (mut dot, mut norm, mut superc) = (0, 0, 0);
    for (wi, w) in h
        .ocr
        .werdl
        .ids(h.ocr.rows[row as usize].words)
        .into_iter()
        .enumerate()
    {
        let (d, n, s) = word_noise_counts(h, w, xh, wi == 0, false);
        dot += d;
        norm += n;
        superc += s;
    }
    let rejected = dot as f64 > norm as f64 * h.lp.textord_noise_rowratio && dot > 2;
    superc < TEXTORD_NOISE_SNCOUNT && rejected
}

/// `Textord::clean_noise_from_words`
pub fn clean_noise_from_words(h: &mut Heap, row: u32) {
    let words = noisy_words(h, row);
    apply_clean_noise_from_words(h, row, &words);
}

/// `WERD::CleanNoise` of the words chosen by [`noisy_words`].
fn apply_clean_noise_from_words(h: &mut Heap, row: u32, words: &[u32]) {
    let xh = h.ocr.rows[row as usize].xheight;
    let sizelimit = h.lp.textord_noise_sizelimit;
    for &w in words {
        h.werd_clean_noise(w, (sizelimit * xh as f64) as f32);
    }
}

/// The words of the row that `clean_noise_from_words` cleans (in row order).
fn noisy_words(h: &Heap, row: u32) -> Vec<u32> {
    let xh = h.ocr.rows[row as usize].xheight;
    let words = h.ocr.werdl.ids(h.ocr.rows[row as usize].words);
    if words.is_empty() || h.lp.textord_no_rejects {
        return Vec::new();
    }
    let normratio = h.lp.textord_noise_normratio;
    let mut dud = vec![0i8; words.len()];
    let (mut dud_words, mut ok_words) = (0, 0);
    for (wi, &w) in words.iter().enumerate() {
        let (dot, norm, _) = word_noise_counts(h, w, xh, wi == 0, true);
        dud[wi] = if dot > 2 && !h.ocr.werds[w as usize].flag(W_REP_CHAR) {
            if dot as f64 > norm as f64 * normratio * 2.0 {
                2
            } else if dot as f64 > norm as f64 * normratio {
                1
            } else {
                0
            }
        } else {
            0
        };
        if dud[wi] == 2 {
            dud_words += 1;
        } else {
            ok_words += 1;
        }
    }
    words
        .iter()
        .enumerate()
        .filter(|&(wi, _)| dud[wi] == 2 || (dud[wi] == 1 && dud_words > ok_words))
        .map(|(_, &w)| w)
        .collect()
}

/// `Textord::clean_small_noise_from_words`
pub fn clean_small_noise_from_words(h: &mut Heap, row: u32) {
    let wl = h.ocr.rows[row as usize].words;
    let mut word_it = EIt::new(&h.ocr.werdl, wl);
    word_it.mark_cycle_pt();
    while !word_it.cycled_list(&h.ocr.werdl) {
        let w = word_it.data();
        let min_size = (TEXTORD_NOISE_HFRACT * h.werd_box(w).height() as f64 + 0.5) as i32;
        let cl = h.ocr.werds[w as usize].cblobs;
        let mut blob_it = EIt::new(&h.cbl, cl);
        blob_it.mark_cycle_pt();
        while !blob_it.cycled_list(&h.cbl) {
            let cb = blob_it.data();
            let ol = h.cblobs[cb as usize].outlines;
            h.ols.remove_small_recursive_list(ol, min_size);
            if h.ols.links.empty(ol) {
                blob_it.extract(&mut h.cbl);
            }
            blob_it.forward(&h.cbl);
        }
        if h.cbl.empty(cl) {
            if !word_it.at_last(&h.ocr.werdl) {
                let next = word_it.data_relative(&h.ocr.werdl, 1);
                if h.ocr.werds[next as usize].flag(W_FUZZY_NON) {
                    h.ocr.werds[next as usize].set_flag(W_FUZZY_NON, false);
                }
            }
            word_it.extract(&mut h.ocr.werdl);
        }
        word_it.forward(&h.ocr.werdl);
    }
}

/// `tweak_row_baseline`
pub fn tweak_row_baseline(h: &mut Heap, row: u32, blshift_maxshift: f64, blshift_xfraction: f64) {
    let words = h.ocr.werdl.ids(h.ocr.rows[row as usize].words);
    let blob_count: usize = words
        .iter()
        .map(|&w| h.cbl.length(h.ocr.werds[w as usize].cblobs) as usize)
        .sum();
    if blob_count == 0 {
        return;
    }
    let bl = h.ocr.rows[row as usize].baseline.clone();
    let xh = h.ocr.rows[row as usize].xheight;
    let segs = bl.segments();
    let mut xstarts = vec![0i32; blob_count + segs + 1];
    let mut coeffs = vec![0f64; (blob_count + segs) * 3];
    let mut src_index = 0usize;
    let mut dest_index = 0usize;
    xstarts[0] = bl.xcoords[0];
    for &w in &words {
        for cb in h.cbl.ids(h.ocr.werds[w as usize].cblobs) {
            let bb = h.cblob_box(cb);
            let x_centre = (bb.l + bb.r) as f32 / 2.0;
            let mut ydiff = (bb.b as f64 - bl.y(x_centre as f64)) as f32;
            if ydiff < 0.0 {
                ydiff = -ydiff / xh;
            } else {
                ydiff /= xh;
            }
            if (ydiff as f64) < blshift_maxshift
                && (bb.height() as f32 / xh) as f64 > blshift_xfraction
            {
                if xstarts[dest_index] as f32 >= x_centre {
                    xstarts[dest_index] = bb.l;
                }
                coeffs[dest_index * 3] = 0.0;
                coeffs[dest_index * 3 + 1] = 0.0;
                coeffs[dest_index * 3 + 2] = bb.b as f64;
                dest_index += 1;
                xstarts[dest_index] = bb.r + 1;
            } else if xstarts[dest_index] as f32 <= x_centre {
                while bl.xcoords[src_index + 1] as f32 <= x_centre && src_index < segs - 1 {
                    if bl.xcoords[src_index + 1] > xstarts[dest_index] {
                        let q = bl.quads[src_index];
                        coeffs[dest_index * 3] = q.a;
                        coeffs[dest_index * 3 + 1] = q.b as f64;
                        coeffs[dest_index * 3 + 2] = q.c as f64;
                        dest_index += 1;
                        xstarts[dest_index] = bl.xcoords[src_index + 1];
                    }
                    src_index += 1;
                }
                let q = bl.quads[src_index];
                coeffs[dest_index * 3] = q.a;
                coeffs[dest_index * 3 + 1] = q.b as f64;
                coeffs[dest_index * 3 + 2] = q.c as f64;
                dest_index += 1;
                xstarts[dest_index] = bl.xcoords[src_index + 1];
            }
        }
    }
    while src_index < segs && bl.xcoords[src_index + 1] <= xstarts[dest_index] {
        src_index += 1;
    }
    while src_index < segs {
        let q = bl.quads[src_index];
        coeffs[dest_index * 3] = q.a;
        coeffs[dest_index * 3 + 1] = q.b as f64;
        coeffs[dest_index * 3 + 2] = q.c as f64;
        dest_index += 1;
        src_index += 1;
        xstarts[dest_index] = bl.xcoords[src_index];
    }
    let cs: Vec<(f64, f64, f64)> = (0..dest_index)
        .map(|i| (coeffs[i * 3], coeffs[i * 3 + 1], coeffs[i * 3 + 2]))
        .collect();
    h.ocr.rows[row as usize].baseline =
        super::geom::QSpline::from_coeffs(&xstarts[..=dest_index], &cs);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Params;

    fn fill_rect(bin: &mut Bitmap, x0: i32, y0: i32, x1: i32, y1: i32) {
        for y in y0..y1 {
            for x in x0..x1 {
                bin.data[(y * bin.w + x) as usize] = 1;
            }
        }
    }

    fn row_from_bitmap(bin: &Bitmap, lp: &LayoutParams, xheight: f32) -> (Heap, u32) {
        let (mut h, block, tb) = find_components_lp(bin, false, lp);
        let bl = h.ocr.blocks[block as usize].rows;
        let mut all_blobs = Vec::new();
        for list in [
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].small_blobs,
            h.to_blocks[tb as usize].large_blobs,
            h.to_blocks[tb as usize].noise_blobs,
        ] {
            for b in h.bbl.ids(list) {
                let cb = h.bb[b as usize].cblob;
                if cb != NIL {
                    all_blobs.push(cb);
                }
            }
        }
        assert!(!all_blobs.is_empty(), "test bitmap produced no blobs");
        let cblobs = h.cbl.new_list();
        for cb in all_blobs {
            h.cbl.push_back(cblobs, cb);
        }
        let w = h.new_werd(cblobs, 0);
        let row = h.push_ocr_row(super::super::ocr::Row {
            kerning: 0,
            spacing: 1,
            xheight,
            ascrise: xheight * 0.7,
            descdrop: -xheight * 0.4,
            bodysize: xheight,
            baseline: super::super::geom::QSpline::from_coeffs(&[0, bin.w], &[(0.0, 0.0, 20.0)]),
            bound_box: TBox::new(0, 0, bin.w, bin.h),
            words: NIL,
            has_drop_cap: false,
            lmargin: 0,
            rmargin: 0,
            para: NIL,
        });
        let wl = h.ocr.rows[row as usize].words;
        let mut wit = EIt::new(&h.ocr.werdl, wl);
        wit.add_after_then_move(&mut h.ocr.werdl, w);
        assert_eq!(h.ocr.werdl.length(wl), 1);
        let mut rit = EIt::new(&h.ocr.rowl, bl);
        rit.add_after_then_move(&mut h.ocr.rowl, row);
        (h, row)
    }

    fn draw_cursive_stroke(bin: &mut Bitmap, x: i32, y_top: i32) {
        // Cursive baseline stroke (72x4) with three upright letter teeth/stems
        // (total 72x26, fill ratio ~0.30, low transition count).
        fill_rect(bin, x, y_top + 22, x + 72, y_top + 26);
        fill_rect(bin, x + 6, y_top + 6, x + 10, y_top + 22);
        fill_rect(bin, x + 32, y_top + 10, x + 36, y_top + 22);
        fill_rect(bin, x + 60, y_top, x + 64, y_top + 22);
    }

    #[test]
    fn clean_noise_from_row_keeps_cursive_words_with_diacritic_dots() {
        // Wide cursive strokes (width > 2 * xh, normal height 26px < 2 * 18px)
        // accompanied by 3 small 5x5 nuqta dots each (dot:norm = 3:1).
        let mut bin = Bitmap::new(600, 100);
        for i in 0..5 {
            let x = 20 + i * 110;
            draw_cursive_stroke(&mut bin, x, 40);
            fill_rect(&mut bin, x + 14, 28, x + 19, 33);
            fill_rect(&mut bin, x + 38, 28, x + 43, 33);
            fill_rect(&mut bin, x + 50, 72, x + 55, 77);
        }
        let lp = LayoutParams::default();
        let (h, row) = row_from_bitmap(&bin, &lp, 18.0);
        let w0 = h.ocr.werdl.ids(h.ocr.rows[row as usize].words)[0];
        let (dots, norm, _) = word_noise_counts(&h, w0, 18.0, true, false);
        assert_eq!((dots, norm), (15, 5));
        assert!(
            !clean_noise_from_row(&h, row),
            "cursive row with wide letter-height strokes and diacritic dots must not be dropped"
        );
    }

    #[test]
    fn clean_noise_from_row_drops_solid_horizontal_bars_with_dots() {
        // Solid filled horizontal bars (72x14, 100% fill) plus stray speckles
        // must not count toward `norm`, even when they fit letter height.
        let mut bin = Bitmap::new(600, 100);
        for i in 0..5 {
            let x = 20 + i * 110;
            fill_rect(&mut bin, x, 46, x + 72, 60);
            fill_rect(&mut bin, x + 10, 28, x + 15, 33);
            fill_rect(&mut bin, x + 30, 28, x + 35, 33);
            fill_rect(&mut bin, x + 50, 70, x + 55, 75);
        }
        let lp = LayoutParams::default();
        let (h, row) = row_from_bitmap(&bin, &lp, 18.0);
        let w0 = h.ocr.werdl.ids(h.ocr.rows[row as usize].words)[0];
        let (dots, norm, _) = word_noise_counts(&h, w0, 18.0, true, false);
        assert_eq!((dots, norm), (15, 0));
        assert!(
            clean_noise_from_row(&h, row),
            "solid horizontal bars with stray dots must still be dropped as noise"
        );
    }

    #[test]
    fn clean_noise_from_row_drops_wide_jagged_smudges_with_dots() {
        // Wide serrated smudges (120x20) have low horizontal transitions at
        // `size / 10 = 12` (larger than tooth height), but dense vertical
        // transitions at `height / 10 = 2` (>= TEXTORD_NOISE_TRANSLIMIT).
        let mut bin = Bitmap::new(640, 100);
        for i in 0..4 {
            let x0 = 20 + i * 150;
            fill_rect(&mut bin, x0, 48, x0 + 120, 52);
            let mut tx = x0;
            while tx + 4 <= x0 + 120 {
                fill_rect(&mut bin, tx, 40, tx + 3, 48);
                fill_rect(&mut bin, tx + 2, 52, tx + 5, 60);
                tx += 8;
            }
            for d in 0..5 {
                let dx = x0 + 8 + d * 24;
                fill_rect(&mut bin, dx, 28, dx + 5, 33);
            }
        }
        let lp = LayoutParams::default();
        let (h, row) = row_from_bitmap(&bin, &lp, 18.0);
        let w0 = h.ocr.werdl.ids(h.ocr.rows[row as usize].words)[0];
        let (dots, norm, _) = word_noise_counts(&h, w0, 18.0, true, false);
        assert_eq!((dots, norm), (20, 0));
        assert!(
            clean_noise_from_row(&h, row),
            "wide jagged smudges with dots must be dropped as noise"
        );
    }

    #[test]
    fn clean_noise_from_row_still_drops_pure_dots_and_thin_rules() {
        let mut dots_only = Bitmap::new(400, 100);
        for i in 0..8 {
            let x = 20 + i * 40;
            fill_rect(&mut dots_only, x, 40, x + 5, 45);
        }
        let lp = LayoutParams::default();
        let (h_dots, row_dots) = row_from_bitmap(&dots_only, &lp, 18.0);
        assert!(clean_noise_from_row(&h_dots, row_dots));

        // Thin horizontal rule (height 4 < sizelimit * 18) plus stray dots.
        let mut rule_and_dots = Bitmap::new(400, 100);
        fill_rect(&mut rule_and_dots, 20, 50, 360, 54);
        for i in 0..6 {
            let x = 30 + i * 50;
            fill_rect(&mut rule_and_dots, x, 35, x + 5, 40);
        }
        let (h_rule, row_rule) = row_from_bitmap(&rule_and_dots, &lp, 18.0);
        assert!(clean_noise_from_row(&h_rule, row_rule));
    }

    #[test]
    fn layout_params_inherits_max_textord_noise_rowratio_across_sublangs() {
        let main = Params::default();
        let mut sub = Params::default();
        assert!(sub.set("textord_noise_rowratio", "20.0"));
        let lp = LayoutParams::from_langs(&main, [&sub]);
        assert_eq!(lp.textord_noise_rowratio, 20.0);
    }

    #[test]
    fn layout_params_keeps_stricter_main_rowratio_against_default_sublang() {
        let mut main = Params::default();
        assert!(main.set("textord_noise_rowratio", "2.0"));
        let sub = Params::default();
        let lp = LayoutParams::from_langs(&main, [&sub]);
        assert_eq!(lp.textord_noise_rowratio, 2.0);
    }
}
