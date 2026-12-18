// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/wordseg.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! wordseg.cpp port: `make_single_word`, `make_words`, `make_real_words`, `make_real_word`,
//! `set_row_spaces`, `row_words`, `row_words2`, `make_rep_words`.
#![allow(dead_code)]

use super::blobbox::Heap;
use super::elist::{EIt, ListId, NIL};
use super::ocr::{W_BOL, W_DONT_CHOP, W_EOL};

/// `make_single_word`: one word from all blobs of each line (PSM 8/9/10/13). The resulting ROWs
/// are appended to the block's row list.
pub fn make_single_word(h: &mut Heap, one_blob: bool, tb: u32) {
    let (rows, block) = (
        h.to_blocks[tb as usize].rows,
        h.to_blocks[tb as usize].block,
    );
    let real_rows = h.ocr.blocks[block as usize].rows;
    let mut row_it = EIt::new(&h.ocr.rowl, real_rows);
    for row in h.rowl.ids(rows) {
        let cblobs = h.cbl.new_list();
        let mut cblob_it = EIt::new(&h.cbl, cblobs);
        let bl = h.rows[row as usize].blobs;
        let mut box_it = EIt::new(&h.bbl, bl);
        while !box_it.empty(&h.bbl) {
            let bblob = box_it.extract(&mut h.bbl);
            let cb = h.bb[bblob as usize].cblob;
            h.bb[bblob as usize].cblob = NIL;
            if h.bb[bblob as usize].joined || (one_blob && !cblob_it.empty(&h.cbl)) {
                if cb != NIL {
                    let dst = h.cblobs[cblob_it.data() as usize].outlines;
                    let src = h.cblobs[cb as usize].outlines;
                    let mut cout = EIt::new(&h.ols.links, dst);
                    cout.move_to_last(&h.ols.links);
                    cout.add_list_after(&mut h.ols.links, src);
                }
            } else if cb != NIL {
                cblob_it.add_after_then_move(&mut h.cbl, cb);
            }
            box_it.forward(&h.bbl);
        }
        let (kern, space) = (
            h.rows[row as usize].kern_size as i16 as i32,
            h.rows[row as usize].space_size as i16 as i32,
        );
        let real_row = h.new_ocr_row_from(row, kern, space);
        let wl = h.ocr.rows[real_row as usize].words;
        let word = h.new_werd(cblobs, 0);
        {
            let w = &mut h.ocr.werds[word as usize];
            w.set_flag(W_BOL, true);
            w.set_flag(W_EOL, true);
            w.set_flag(W_DONT_CHOP, one_blob);
        }
        let mut word_it = EIt::new(&h.ocr.werdl, wl);
        word_it.add_after_then_move(&mut h.ocr.werdl, word);
        h.recalc_row_box(real_row);
        row_it.add_after_then_move(&mut h.ocr.rowl, real_row);
    }
}

/// `make_real_word`: WERD of `blobcount` blobs from position `box_it`.
pub fn make_real_word(
    h: &mut Heap,
    box_it: &mut EIt,
    blobcount: i32,
    bol: bool,
    blanks: u8,
) -> u32 {
    let cblobs = h.cbl.new_list();
    let mut cblob_it = EIt::new(&h.cbl, cblobs);
    for _ in 0..blobcount {
        let bblob = box_it.extract(&mut h.bbl);
        let cb = h.bb[bblob as usize].cblob;
        h.bb[bblob as usize].cblob = NIL;
        if h.bb[bblob as usize].joined {
            if cb != NIL {
                let dst = h.cblobs[cblob_it.data() as usize].outlines;
                let src = h.cblobs[cb as usize].outlines;
                let mut cout = EIt::new(&h.ols.links, dst);
                cout.move_to_last(&h.ols.links);
                cout.add_list_after(&mut h.ols.links, src);
            }
        } else if cb != NIL {
            cblob_it.add_after_then_move(&mut h.cbl, cb);
        }
        box_it.forward(&h.bbl);
    }
    let blanks = if blanks < 1 { 1 } else { blanks };
    let word = h.new_werd(cblobs, blanks);
    if bol {
        h.ocr.werds[word as usize].set_flag(W_BOL, true);
    }
    if box_it.at_first(&h.bbl) {
        h.ocr.werds[word as usize].set_flag(W_EOL, true);
    }
    word
}

/// `make_words`: fixed-pitch detection, word gap thresholds and ROW/WERD creation.
pub fn make_words(h: &mut Heap, gradient: f32, tbs: &[u32]) {
    if h.lp.textord_use_cjk_fp_model {
        super::cjkpitch::compute_fixed_pitch_cjk(h, tbs);
    } else {
        super::topitch::compute_fixed_pitch(h, tbs, gradient);
    }
    super::tospace::to_spacing(h, tbs);
    for &tb in tbs {
        make_real_words(h, tb);
    }
}

/// `make_real_words`: BLOCK rows from TO_BLOCK rows.
pub fn make_real_words(h: &mut Heap, tb: u32) {
    use super::blobbox::PitchType;
    let (rows, block) = (
        h.to_blocks[tb as usize].rows,
        h.to_blocks[tb as usize].block,
    );
    let real_rows = h.ocr.blocks[block as usize].rows;
    let rl = h.rowl.ids(rows);
    if rl.is_empty() {
        return;
    }
    let mut real_it = EIt::new(&h.ocr.rowl, real_rows);
    let non_text = !h.ocr.blocks[block as usize].is_text();
    let force_prop = h.lp.textord_force_make_prop_words;
    for row in rl {
        let mut real_row = NIL;
        let empty = h.bbl.empty(h.rows[row as usize].blobs);
        if empty && !h.rows[row as usize].rep_words.is_empty() {
            real_row = make_rep_words(h, row, tb);
        } else if !empty {
            let pd = h.rows[row as usize].pitch_decision;
            if force_prop || non_text || pd == PitchType::DefProp || pd == PitchType::CorrProp {
                real_row = super::tospace::make_prop_words(h, row);
            } else if pd == PitchType::DefFixed || pd == PitchType::CorrFixed {
                real_row = super::fpchop::fixed_pitch_words(h, row);
            } else {
                panic!("make_real_words: no line spacing decision");
            }
        }
        if real_row != NIL {
            real_it.add_after_then_move(&mut h.ocr.rowl, real_row);
        }
    }
    // BLOCK::set_stats + check_pitch
    let t = &h.to_blocks[tb as usize];
    let (prop, kern, space, pitch) = (
        t.fixed_pitch == 0.0,
        t.kern_size as i16 as i32,
        t.space_size as i16 as i32,
        t.fixed_pitch as i16 as i32,
    );
    let b = &mut h.ocr.blocks[block as usize];
    b.proportional = prop;
    b.kerning = kern;
    b.spacing = space;
    b.pitch = pitch;
    // check_pitch
    b.pitch = -1;
}

/// `make_rep_words`
fn make_rep_words(h: &mut Heap, row: u32, tb: u32) -> u32 {
    let rep = std::mem::take(&mut h.rows[row as usize].rep_words);
    if rep.is_empty() {
        return NIL;
    }
    let xh = h.to_blocks[tb as usize].xheight;
    h.rows[row as usize].xheight = xh;
    let (kern, space) = (
        h.to_blocks[tb as usize].kern_size as i16 as i32,
        h.to_blocks[tb as usize].space_size as i16 as i32,
    );
    let real_row = h.new_ocr_row_from(row, kern, space);
    let wl = h.ocr.rows[real_row as usize].words;
    for w in rep {
        h.ocr.werdl.push_back(wl, w);
    }
    h.recalc_row_box(real_row);
    real_row
}

/// Ids of the words in a list (helper)
pub fn row_words_ids(h: &Heap, row: u32) -> Vec<u32> {
    h.ocr.werdl.ids(h.ocr.rows[row as usize].words)
}

pub fn _unused(_: ListId) {}
