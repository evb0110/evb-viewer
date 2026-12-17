// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/textord.cpp
//   (C) Copyright 2009, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Port of textord.cpp: `Textord::TextordPage` (without column finding: PSM 5-13 and after ColumnFinder
//! the shared line/word stage for blocks).
#![allow(dead_code)]

use super::baseline::baseline_detect;
use super::blobbox::Heap;
use super::geom::FCoord;
use super::makerow::{make_rows, make_single_row};
use super::outline::Bitmap;
use super::tordmain::find_components_lp;

/// Tesseract PageSegMode numbers
pub mod psm {
    pub const OSD_ONLY: i32 = 0;
    pub const AUTO_OSD: i32 = 1;
    pub const AUTO_ONLY: i32 = 2;
    pub const AUTO: i32 = 3;
    pub const SINGLE_COLUMN: i32 = 4;
    pub const SINGLE_BLOCK_VERT_TEXT: i32 = 5;
    pub const SINGLE_BLOCK: i32 = 6;
    pub const SINGLE_LINE: i32 = 7;
    pub const SINGLE_WORD: i32 = 8;
    pub const CIRCLE_WORD: i32 = 9;
    pub const SINGLE_CHAR: i32 = 10;
    pub const SPARSE_TEXT: i32 = 11;
    pub const SPARSE_TEXT_OSD: i32 = 12;
    pub const RAW_LINE: i32 = 13;

    pub fn line_find_enabled(p: i32) -> bool {
        (AUTO_OSD..=SINGLE_BLOCK).contains(&p)
    }
    pub fn col_find_enabled(p: i32) -> bool {
        (AUTO_OSD..=AUTO).contains(&p)
    }
    pub fn block_find_enabled(p: i32) -> bool {
        (AUTO_OSD..=SINGLE_COLUMN).contains(&p)
    }
    pub fn word_find_enabled(p: i32) -> bool {
        (AUTO_OSD..=SINGLE_LINE).contains(&p) || p == SPARSE_TEXT || p == SPARSE_TEXT_OSD
    }
    pub fn sparse(p: i32) -> bool {
        p == SPARSE_TEXT || p == SPARSE_TEXT_OSD
    }
    pub fn osd_enabled(p: i32) -> bool {
        p <= AUTO_OSD || p == SPARSE_TEXT_OSD
    }
    pub fn orientation_enabled(p: i32) -> bool {
        p <= AUTO || p == SPARSE_TEXT_OSD
    }
}

/// Line stage (TextordPage before make_words): whole-page block (modes that do not use AutoPageSeg).
/// Returns: (heap, TO_BLOCK ids, skew).
pub fn textord_rows_single_block(
    bin: &Bitmap,
    pageseg_mode: i32,
    lp: &super::lparams::LayoutParams,
) -> (Heap, Vec<u32>, f32) {
    let (mut h, block, tb) = find_components_lp(bin, false, lp);
    let tbs = vec![tb];
    if pageseg_mode == psm::SINGLE_BLOCK_VERT_TEXT {
        // TextordPage: a vertical text block is rotated 90 degrees counter-clockwise
        let anticlockwise90 = FCoord::new(0.0, 1.0);
        let clockwise90 = FCoord::new(0.0, -1.0);
        let bx = h.ocr.blocks[block as usize].bx;
        h.ocr.blocks[block as usize].poly = Some(super::colpartset::poly_block_from_box(
            &bx,
            super::ocr::PolyType::VerticalText,
        ));
        h.to_block_rotate(tb, anticlockwise90);
        h.ocr.blocks[block as usize].re_rotation = clockwise90;
        h.ocr.blocks[block as usize].classify_rotation = clockwise90;
    }
    let gradient = rows_and_baselines(&mut h, &tbs, pageseg_mode, FCoord::new(1.0, 0.0));
    (h, tbs, gradient)
}

/// `TextordPage` whole page single block (modes that do not use AutoPageSeg: 5-10, 13): lines, words,
/// cleanup. Returns: the heap and the remaining BLOCK ids (reading order).
pub fn textord_page_single_block(
    bin: &Bitmap,
    pageseg_mode: i32,
    lp: &super::lparams::LayoutParams,
) -> (Heap, Vec<u32>) {
    let (mut h, tbs, gradient) = textord_rows_single_block(bin, pageseg_mode, lp);
    let blocks = words_and_cleanup(&mut h, &tbs, pageseg_mode, gradient);
    (h, blocks)
}

/// `SegmentPage` with UNLV zone blocks (see [`super::uzn`]): `TextordPage` in `PSM_SINGLE_BLOCK` on one
/// block per zone (`find_components` over the blocks, no AutoPageSeg, no deskew), lines, words, cleanup.
/// The blocks are left-to-right (`BLOCK::right_to_left` false whatever the language). Returns: the heap and
/// the remaining BLOCK ids (zone order).
pub fn textord_page_zones(
    bin: &Bitmap,
    zones: &[super::uzn::Zone],
    lp: &super::lparams::LayoutParams,
) -> (Heap, Vec<u32>) {
    let (mut h, _, tbs) = super::tordmain::find_components_zones(bin, zones, lp);
    let gradient = rows_and_baselines(&mut h, &tbs, psm::SINGLE_BLOCK, FCoord::new(1.0, 0.0));
    let blocks = words_and_cleanup(&mut h, &tbs, psm::SINGLE_BLOCK, gradient);
    (h, blocks)
}

/// The word and cleanup part of `TextordPage`.
pub fn words_and_cleanup(h: &mut Heap, tbs: &[u32], pageseg_mode: i32, gradient: f32) -> Vec<u32> {
    if psm::word_find_enabled(pageseg_mode) {
        super::wordseg::make_words(h, gradient, tbs);
    } else {
        super::wordseg::make_single_word(h, pageseg_mode == psm::SINGLE_CHAR, tbs[0]);
    }
    let mut out = Vec::new();
    for &tb in tbs {
        let block = h.to_blocks[tb as usize].block;
        if !super::tordmain::cleanup_block(h, block, psm::word_find_enabled(pageseg_mode)) {
            out.push(block);
        }
    }
    out
}

/// The `LSTMRecognizeWord` box of a PSM 8 / 13 (make_single_word) single word (with the baseline
/// extension applied that languages NOT using PSM 8/13 use, before padding; Tesseract coordinates). All blobs on a single
/// line (including small/noise/large); with PSM 13 a flat baseline, no underline/forward joining; no word
/// noise cleanup (`cleanup_blocks(clean_noise=false)`).
pub fn single_word_box(bin: &Bitmap, pageseg_mode: i32) -> super::geom::TBox {
    single_word_box_lp(bin, pageseg_mode, &super::lparams::LayoutParams::default())
}

/// [`single_word_box`], with the main language's layout parameters (`SegmentPage` + `PrepareForTessOCR`: Devanagari
/// split, tosp_*, CJK parameters). Empty box if there is no word.
pub fn single_word_box_lp(
    bin: &Bitmap,
    pageseg_mode: i32,
    lp: &super::lparams::LayoutParams,
) -> super::geom::TBox {
    single_word(bin, pageseg_mode, lp).map_or(super::geom::TBox::NULL, |w| w.line_box)
}

/// The single word of PSM 8 / 13: see [`single_word`].
pub(crate) struct SingleWord {
    /// `LSTMRecognizeWord` box: `werd_box` with the baseline extension
    pub line_box: super::geom::TBox,
    /// `WERD::bounding_box`
    pub werd_box: super::geom::TBox,
    /// number of blobs (`WERD::cblob_list`)
    pub blobs: usize,
}

/// The word behind [`single_word_box_lp`]; `None` if the image has none.
pub(crate) fn single_word(
    bin: &Bitmap,
    pageseg_mode: i32,
    lp: &super::lparams::LayoutParams,
) -> Option<SingleWord> {
    let (h, blocks) = super::api::segment_page(
        bin,
        super::colfind::K_MIN_CREDIBLE_RESOLUTION,
        pageseg_mode,
        false,
        lp,
    );
    let block = *blocks.first()?;
    let rl = h.ocr.blocks[block as usize].rows;
    let row = h.ocr.rowl.first(rl);
    if row == super::elist::NIL {
        return None;
    }
    let word = h.ocr.werdl.first(h.ocr.rows[row as usize].words);
    if word == super::elist::NIL {
        return None;
    }
    let werd_box = h.werd_box(word);
    let blobs = h.cbl.ids(h.ocr.werds[word as usize].cblobs).len();
    let mut wb = werd_box;
    let r = &h.ocr.rows[row as usize];
    let baseline = r.base_line(((wb.l + wb.r) / 2) as f32);
    if baseline + r.descdrop < wb.b as f32 {
        wb.set_bottom((baseline + r.descdrop) as i32);
    }
    if baseline + r.xheight + r.ascrise > wb.t as f32 {
        wb.set_top((baseline + r.xheight + r.ascrise) as i32);
    }
    Some(SingleWord {
        line_box: wb,
        werd_box,
        blobs,
    })
}

/// The line and baseline part of `TextordPage` (TO_BLOCKs ready).
pub fn rows_and_baselines(h: &mut Heap, tbs: &[u32], pageseg_mode: i32, reskew: FCoord) -> f32 {
    let gradient = if psm::line_find_enabled(pageseg_mode) {
        make_rows(h, tbs)
    } else if !psm::sparse(pageseg_mode) {
        make_single_row(h, pageseg_mode != psm::RAW_LINE, tbs[0], tbs)
    } else {
        0.0
    };
    // use_box_bottoms = splitting || cjk_mode (SegmentPage)
    let ubb = h.lp.use_box_bottoms();
    baseline_detect(h, tbs, reskew, ubb, pageseg_mode != psm::RAW_LINE);
    gradient
}

/// `AutoPageSeg` + `TextordPage` (PSM 1-4, 11, 12): column finding, lines, words, cleanup and
/// diacritic transfer. `bin` ends up with the lines erased. Returns: the heap, the remaining BLOCK ids (reading
/// order) and the AutoPageSeg output (deskew/reskew, estimated resolution).
pub fn textord_page_auto(
    bin: &mut Bitmap,
    source_resolution: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
) -> (Heap, Vec<u32>, super::colfind::AutoSegOut) {
    textord_page_auto_in(bin, false, source_resolution, pageseg_mode, rtl, lp)
}

/// [`textord_page_auto`]; `release`: `bin` is not needed afterwards (see `colfind::auto_page_seg_in`).
pub(crate) fn textord_page_auto_in(
    bin: &mut Bitmap,
    release: bool,
    source_resolution: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
) -> (Heap, Vec<u32>, super::colfind::AutoSegOut) {
    let (mut h, out) =
        super::colfind::auto_page_seg_in(bin, release, source_resolution, pageseg_mode, rtl, lp);
    let tbs = h.tbl.ids(out.to_blocks);
    if h.ocr.blockl.empty(out.blocks) {
        return (h, Vec::new(), out);
    }
    if !psm::sparse(pageseg_mode) {
        for &tb in &tbs {
            super::tordmain::filter_blobs(&mut h, tb);
        }
    }
    let gradient = rows_and_baselines(&mut h, &tbs, pageseg_mode, out.reskew);
    if psm::word_find_enabled(pageseg_mode) {
        super::wordseg::make_words(&mut h, gradient, &tbs);
    } else {
        super::wordseg::make_single_word(&mut h, pageseg_mode == psm::SINGLE_CHAR, tbs[0]);
    }
    // cleanup_blocks: in BLOCK_LIST order; empty blocks are removed from the list
    let all_blocks = h.ocr.blockl.ids(out.blocks);
    let emptied =
        super::tordmain::cleanup_blocks(&mut h, &all_blocks, psm::word_find_enabled(pageseg_mode));
    let blocks: Vec<u32> = all_blocks
        .into_iter()
        .zip(emptied)
        .filter(|&(_, e)| !e)
        .map(|(b, _)| b)
        .collect();
    transfer_diacritics_to_block_groups(&mut h, out.diacritic_blobs, &blocks);
    (h, blocks, out)
}

/// `Textord::TransferDiacriticsToBlockGroups(diacritic_blobs, blocks)` + `TransferDiacriticsToWords`
pub fn transfer_diacritics_to_block_groups(
    h: &mut Heap,
    diacritic_blobs: super::elist::ListId,
    blocks: &[u32],
) {
    const K_MAX_ANGLE_DIFF: f64 = 0.01;
    struct Group {
        bx: super::geom::TBox,
        rotation: FCoord,
        angle: f32,
        min_xheight: f32,
        blocks: Vec<u32>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for &b in blocks {
        let blk = &h.ocr.blocks[b as usize];
        if !blk.is_text() {
            continue;
        }
        let block_angle = blk.re_rotation.angle();
        let mut best_g = 0usize;
        let mut best_angle_diff = f32::MAX as f64;
        for (gi, g) in groups.iter().enumerate() {
            let mut angle_diff = ((block_angle - g.angle) as f64).abs();
            if angle_diff > std::f64::consts::PI {
                angle_diff = (angle_diff - 2.0 * std::f64::consts::PI).abs();
            }
            if angle_diff < best_angle_diff {
                best_angle_diff = angle_diff;
                best_g = gi;
            }
        }
        if best_angle_diff > K_MAX_ANGLE_DIFF {
            groups.push(Group {
                bx: blk.bx,
                rotation: blk.re_rotation,
                angle: blk.re_rotation.angle(),
                min_xheight: blk.xheight as f32,
                blocks: vec![b],
            });
        } else {
            let g = &mut groups[best_g];
            g.blocks.push(b);
            g.bx.add(&blk.bx);
            let x_height = blk.xheight as f32;
            if x_height < g.min_xheight {
                g.min_xheight = x_height;
            }
        }
    }
    for g in &groups {
        if g.bx.null_box() {
            continue;
        }
        // WordGrid(min_xheight, botleft, topright): WordWithBox boxes (WERD::bounding_box) are locked in
        let mut grid =
            super::bbgrid::BBGrid::new(g.min_xheight as i32, g.bx.botleft(), g.bx.topright());
        // word id -> WordWithBox box (ids index the word arena)
        let mut boxes: Vec<super::geom::TBox> = vec![super::geom::TBox::NULL; h.ocr.werds.len()];
        for &b in &g.blocks {
            for r in h.ocr.rowl.ids(h.ocr.blocks[b as usize].rows) {
                for w in h.ocr.werdl.ids(h.ocr.rows[r as usize].words) {
                    // WordWithBox: WERD::bounding_box, expanded in every direction by its height
                    let mut wb = h.werd_box(w);
                    let height = wb.height();
                    wb.pad(height, height);
                    boxes[w as usize] = wb;
                    grid.insert_bbox(true, true, w, &|i| boxes[i as usize]);
                }
            }
        }
        let mut rotation = g.rotation;
        rotation.y = -rotation.y;
        // TransferDiacriticsToWords
        for blob in h.bbl.ids(diacritic_blobs) {
            let mut blob_box = h.bb[blob as usize].bx;
            blob_box.rotate(rotation);
            let mut ws = super::bbgrid::GridSearch::new();
            ws.start_rect_search(&grid, &blob_box);
            let mut best_above = super::elist::NIL;
            let mut best_below = super::elist::NIL;
            let mut best_above_distance = 0;
            let mut best_below_distance = 0;
            loop {
                let word = ws.next_rect_search(&grid, &|i| boxes[i as usize]);
                if word == super::elist::NIL {
                    break;
                }
                if h.ocr.werds[word as usize].flag(super::ocr::W_REP_CHAR) {
                    continue;
                }
                let word_box = h.werd_true_box(word);
                let mut x_distance = blob_box.x_gap(&word_box);
                let mut y_distance = blob_box.y_gap(&word_box);
                if x_distance > 0 {
                    if word_box.major_y_overlap(&blob_box) && blob_box.l > word_box.r {
                        x_distance /= 2;
                    }
                    y_distance += x_distance;
                }
                if word_box.y_middle() > blob_box.y_middle()
                    && (best_above == super::elist::NIL || y_distance < best_above_distance)
                {
                    best_above = word;
                    best_above_distance = y_distance;
                }
                if word_box.y_middle() <= blob_box.y_middle()
                    && (best_below == super::elist::NIL || y_distance < best_below_distance)
                {
                    best_below = word;
                    best_below_distance = y_distance;
                }
            }
            let above_good = best_above != super::elist::NIL
                && (best_below == super::elist::NIL
                    || best_above_distance < best_below_distance + blob_box.height());
            let below_good = best_below != super::elist::NIL
                && best_below != best_above
                && (best_above == super::elist::NIL
                    || best_below_distance < best_above_distance + blob_box.height());
            for (good, word) in [(below_good, best_below), (above_good, best_above)] {
                if good {
                    let cb = h.bb[blob as usize].cblob;
                    let src = h.cblobs[cb as usize];
                    let copied = h.ols.deep_copy_blob(&src);
                    h.ols.rotate_outline_list(copied.outlines, rotation);
                    let c = h.add_cblob(copied);
                    let rl = h.ocr.werds[word as usize].rej_cblobs;
                    h.cbl.push_back(rl, c);
                }
            }
        }
    }
}
