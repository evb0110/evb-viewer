// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/fpchop.cpp
//   (C) Copyright 1993, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! fpchop.cpp port: splitting outlines at a vertical chop line (`split_to_blob`,
//! `fixed_chop_cblob`, `fixed_split_coutline`, `fixed_chop_coutline`, C_OUTLINE_FRAG merging) and
//! word generation from a fixed-pitch row (`fixed_pitch_words`, `add_repeated_word`).
#![allow(dead_code)]

use super::blobbox::Heap;
use super::elist::{EIt, Links, ListId, NIL};
use super::geom::{ICoord, TBox};
use super::ocr::{W_BOL, W_DONT_CHOP, W_EOL, W_REP_CHAR};
use super::outline::{K_MAX_OUTLINE_LENGTH, Outlines, STEP_COORDS};

pub const TEXTORD_FP_CHOP_ERROR: i32 = 2;

/// C_OUTLINE_FRAG
#[derive(Clone, Debug)]
struct Frag {
    start: ICoord,
    end: ICoord,
    ycoord: i32,
    /// None = tail end (no steps)
    steps: Option<Vec<u8>>,
    other_end: u32,
}

#[derive(Default)]
struct Frags {
    f: Vec<Frag>,
    l: Links,
}

impl Frags {
    fn new() -> Frags {
        Frags {
            f: Vec::new(),
            l: Links::new(false),
        }
    }
    fn add(&mut self, fr: Frag) -> u32 {
        self.f.push(fr);
        self.l.add_elem()
    }
}

impl Outlines {
    /// `C_OUTLINE(ICOORD startpt, DIR128 *new_steps, int16_t length)`: cancels back-and-forth steps.
    pub fn outline_from_steps(&mut self, startpt: ICoord, new_steps: &[u8]) -> u32 {
        let length = new_steps.len();
        let mut steps = vec![0u8; length];
        let mut pos = startpt;
        let mut bx = TBox::NULL;
        let lastdir = new_steps[length - 1] as i32 * 32;
        let mut prevdir = lastdir;
        let mut stepindex: i64 = 0;
        let diff = |a: i32, b: i32| {
            let mut r = a - b;
            if r > 64 {
                r -= 128;
            } else if r < -64 {
                r += 128;
            }
            r
        };
        for &nd in new_steps {
            bx.add(&TBox::from_pts(pos, pos));
            let dir = nd as i32 * 32;
            steps[stepindex as usize] = nd;
            let dirdiff = diff(dir, prevdir);
            pos += STEP_COORDS[nd as usize];
            if (dirdiff == 64 || dirdiff == -64) && stepindex > 0 {
                stepindex -= 2;
                prevdir = if stepindex >= 0 {
                    steps[stepindex as usize] as i32 * 32
                } else {
                    lastdir
                };
            } else {
                prevdir = dir;
            }
            stepindex += 1;
        }
        let mut start = startpt;
        loop {
            let dirdiff = diff(
                steps[(stepindex - 1) as usize] as i32 * 32,
                steps[0] as i32 * 32,
            );
            if dirdiff == 64 || dirdiff == -64 {
                start += STEP_COORDS[steps[0] as usize];
                stepindex -= 2;
                for i in 0..stepindex as usize {
                    steps[i] = steps[i + 1];
                }
            }
            if !(stepindex > 1 && (dirdiff == 64 || dirdiff == -64)) {
                break;
            }
        }
        steps.truncate(stepindex.max(0) as usize);
        self.add(bx, start, steps)
    }
}

/// `C_OUTLINE_FRAG::close`: None = too long (cannot be merged)
fn frag_close(ols: &mut Outlines, fr: &Frag) -> Option<u32> {
    let steps = fr.steps.as_ref().expect("close: chunk has no steps");
    let mut fake_count = fr.start.y - fr.end.y;
    let fake_step: u8 = if fake_count < 0 {
        fake_count = -fake_count;
        1 // DIR128 32
    } else {
        3 // DIR128 96
    };
    let new_count = steps.len() as i32 + fake_count;
    if new_count > K_MAX_OUTLINE_LENGTH {
        return None;
    }
    let mut ns = steps.clone();
    ns.extend(std::iter::repeat_n(fake_step, fake_count as usize));
    Some(ols.outline_from_steps(fr.start, &ns))
}

/// `split_to_blob`: `blob` (BLOBNBOX, may be NIL) is chopped; the pieces go to the left/right outline lists.
pub fn split_to_blob(
    h: &mut Heap,
    blob: u32,
    chop_coord: i32,
    pitch_error: f32,
    left: ListId,
    right: ListId,
) {
    let real_cblob = if blob != NIL {
        let c = h.bb[blob as usize].cblob;
        h.bb[blob as usize].cblob = NIL;
        h.bb[blob as usize].owns_cblob = false;
        c
    } else {
        NIL
    };
    if !h.ols.links.empty(right) || real_cblob != NIL {
        fixed_chop_cblob(h, real_cblob, chop_coord, pitch_error, left, right);
    }
}

/// `fixed_chop_cblob`
fn fixed_chop_cblob(
    h: &mut Heap,
    blob: u32,
    chop_coord: i32,
    pitch_error: f32,
    left: ListId,
    right: ListId,
) {
    let mut left_it = EIt::new(&h.ols.links, left);
    let mut right_it = EIt::new(&h.ols.links, right);
    let new_outlines = h.ols.links.new_list();
    let mut new_it = EIt::new(&h.ols.links, new_outlines);
    if !right_it.empty(&h.ols.links) {
        while !right_it.empty(&h.ols.links) {
            let old = right_it.extract(&mut h.ols.links);
            right_it.forward(&h.ols.links);
            fixed_split_coutline(
                &mut h.ols,
                old,
                chop_coord,
                pitch_error,
                &mut left_it,
                &mut new_it,
            );
        }
        right_it.add_list_before(&mut h.ols.links, new_outlines);
    }
    if blob != NIL {
        let bl = h.cblobs[blob as usize].outlines;
        let mut blob_it = EIt::new(&h.ols.links, bl);
        blob_it.mark_cycle_pt();
        while !blob_it.cycled_list(&h.ols.links) {
            let o = blob_it.extract(&mut h.ols.links);
            fixed_split_coutline(
                &mut h.ols,
                o,
                chop_coord,
                pitch_error,
                &mut left_it,
                &mut right_it,
            );
            blob_it.forward(&h.ols.links);
        }
    }
}

/// `fixed_split_coutline`
fn fixed_split_coutline(
    ols: &mut Outlines,
    srcline: u32,
    chop_coord: i32,
    pitch_error: f32,
    left_it: &mut EIt,
    right_it: &mut EIt,
) {
    let srcbox = ols.get(srcline).bx;
    if srcbox.l + srcbox.r <= chop_coord * 2 && (srcbox.r as f32) < chop_coord as f32 + pitch_error
    {
        left_it.add_after_then_move(&mut ols.links, srcline);
    } else if srcbox.l + srcbox.r > chop_coord * 2
        && srcbox.l as f32 > chop_coord as f32 - pitch_error
    {
        right_it.add_before_stay_put(&mut ols.links, srcline);
    } else {
        let mut left_frags = Frags::new();
        let lf = left_frags.l.new_list();
        let mut right_frags = Frags::new();
        let rf = right_frags.l.new_list();
        // the left and right piece lists are kept in a single store (separate lists)
        let mut frags = Frags::new();
        let (lfl, rfl) = (frags.l.new_list(), frags.l.new_list());
        let _ = (lf, rf, &mut left_frags, &mut right_frags);
        if fixed_chop_coutline(ols, srcline, chop_coord, pitch_error, &mut frags, lfl, rfl) {
            let left_ch = ols.links.new_list();
            let right_ch = ols.links.new_list();
            let mut left_ch_it = EIt::new(&ols.links, left_ch);
            let mut right_ch_it = EIt::new(&ols.links, right_ch);
            let children = ols.get(srcline).children;
            let mut child_it = EIt::new(&ols.links, children);
            child_it.mark_cycle_pt();
            while !child_it.cycled_list(&ols.links) {
                let child = child_it.extract(&mut ols.links);
                let cb = ols.get(child).bx;
                if cb.r < chop_coord {
                    left_ch_it.add_after_then_move(&mut ols.links, child);
                } else if cb.l > chop_coord {
                    right_ch_it.add_after_then_move(&mut ols.links, child);
                } else if fixed_chop_coutline(ols, child, chop_coord, 0.0, &mut frags, lfl, rfl) {
                    // deleted
                } else if cb.l + cb.r <= chop_coord * 2 {
                    left_ch_it.add_after_then_move(&mut ols.links, child);
                } else {
                    right_ch_it.add_after_then_move(&mut ols.links, child);
                }
                child_it.forward(&ols.links);
            }
            close_chopped_cfragments(ols, &mut frags, lfl, left_ch, pitch_error, left_it);
            close_chopped_cfragments(ols, &mut frags, rfl, right_ch, pitch_error, right_it);
        } else if srcbox.l + srcbox.r <= chop_coord * 2 {
            left_it.add_after_then_move(&mut ols.links, srcline);
        } else {
            right_it.add_before_stay_put(&mut ols.links, srcline);
        }
    }
}

/// `fixed_chop_coutline`
fn fixed_chop_coutline(
    ols: &mut Outlines,
    srcline: u32,
    chop_coord: i32,
    pitch_error: f32,
    frags: &mut Frags,
    left_frags: ListId,
    right_frags: ListId,
) -> bool {
    let ol = ols.get(srcline).clone();
    let length = ol.steps.len() as i32;
    let mut pos = ol.start;
    let mut left_edge = pos.x;
    let mut tail_index = 0i32;
    let mut tail_pos = pos;
    for si in 0..length {
        if pos.x < left_edge {
            left_edge = pos.x;
            tail_index = si;
            tail_pos = pos;
        }
        pos += ol.step(si as usize);
    }
    if left_edge as f32 >= chop_coord as f32 - pitch_error {
        return false;
    }
    let startindex = tail_index;
    let mut first_frag = true;
    let mut head_index = tail_index;
    let mut head_pos = tail_pos;
    let (mut first_index, mut first_pos) = (0i32, ICoord::default());
    let adv = |ti: &mut i32, tp: &mut ICoord| {
        *tp += ol.step(*ti as usize);
        *ti += 1;
        if *ti == length {
            *ti = 0;
        }
    };
    loop {
        loop {
            adv(&mut tail_index, &mut tail_pos);
            if !(tail_pos.x != chop_coord && tail_index != startindex) {
                break;
            }
        }
        if tail_index == startindex {
            if first_frag {
                return false;
            } else {
                break;
            }
        }
        if !first_frag {
            save_chop_cfragment(
                head_index, head_pos, tail_index, tail_pos, &ol.steps, frags, left_frags,
            );
        } else {
            first_index = tail_index;
            first_pos = tail_pos;
            first_frag = false;
        }
        while ol.step(tail_index as usize).x == 0 {
            adv(&mut tail_index, &mut tail_pos);
        }
        head_index = tail_index;
        head_pos = tail_pos;
        while ol.step(tail_index as usize).x > 0 {
            loop {
                adv(&mut tail_index, &mut tail_pos);
                if tail_pos.x == chop_coord {
                    break;
                }
            }
            save_chop_cfragment(
                head_index,
                head_pos,
                tail_index,
                tail_pos,
                &ol.steps,
                frags,
                right_frags,
            );
            while ol.step(tail_index as usize).x == 0 {
                adv(&mut tail_index, &mut tail_pos);
            }
            head_index = tail_index;
            head_pos = tail_pos;
        }
        if tail_index == startindex {
            break;
        }
    }
    save_chop_cfragment(
        head_index,
        head_pos,
        first_index,
        first_pos,
        &ol.steps,
        frags,
        left_frags,
    );
    true
}

/// `save_chop_cfragment`
fn save_chop_cfragment(
    head_index: i32,
    head_pos: ICoord,
    tail_index: i32,
    tail_pos: ICoord,
    steps: &[u8],
    frags: &mut Frags,
    list: ListId,
) {
    let len = steps.len() as i32;
    let mut stepcount = tail_index - head_index;
    if stepcount < 0 {
        stepcount += len;
    }
    let mut jump = tail_pos.y - head_pos.y;
    if jump < 0 {
        jump = -jump;
    }
    if jump == stepcount {
        return;
    }
    // C_OUTLINE_FRAG(head_pos, tail_pos, srcline, head_index, tail_index)
    let mut fs = Vec::with_capacity(stepcount as usize);
    let mut i = head_index;
    for _ in 0..stepcount {
        fs.push(steps[(i % len) as usize]);
        i += 1;
    }
    let head = frags.add(Frag {
        start: head_pos,
        end: tail_pos,
        ycoord: head_pos.y,
        steps: Some(fs),
        other_end: NIL,
    });
    let tail = frags.add(Frag {
        start: head_pos,
        end: tail_pos,
        ycoord: tail_pos.y,
        steps: None,
        other_end: head,
    });
    frags.f[head as usize].other_end = tail;
    add_frag_to_list(frags, head, list);
    add_frag_to_list(frags, tail, list);
}

/// `add_frag_to_list`: in increasing ycoord order
fn add_frag_to_list(frags: &mut Frags, frag: u32, list: ListId) {
    let mut it = EIt::new(&frags.l, list);
    if !frags.l.empty(list) {
        it.mark_cycle_pt();
        while !it.cycled_list(&frags.l) {
            let d = &frags.f[it.data() as usize];
            let fr = &frags.f[frag as usize];
            if d.ycoord > fr.ycoord
                || (d.ycoord == fr.ycoord && frags.f[fr.other_end as usize].ycoord < fr.ycoord)
            {
                it.add_before_then_move(&mut frags.l, frag);
                return;
            }
            it.forward(&frags.l);
        }
    }
    it.add_to_end(&mut frags.l, frag);
}

/// `close_chopped_cfragments`
fn close_chopped_cfragments(
    ols: &mut Outlines,
    frags: &mut Frags,
    list: ListId,
    children: ListId,
    pitch_error: f32,
    dest_it: &mut EIt,
) {
    let mut frag_it = EIt::new(&frags.l, list);
    let mut child_it = EIt::new(&ols.links, children);
    while !frag_it.empty(&frags.l) {
        frag_it.move_to_first(&frags.l);
        let bottom = frag_it.extract(&mut frags.l);
        frag_it.forward(&frags.l);
        let top0 = frag_it.data();
        let (bs, ts) = (
            frags.f[bottom as usize].steps.is_some(),
            frags.f[top0 as usize].steps.is_some(),
        );
        if bs == ts
            && frags.f[frag_it.data_relative(&frags.l, 1) as usize].ycoord
                == frags.f[top0 as usize].ycoord
        {
            frag_it.forward(&frags.l);
        }
        let top = frag_it.extract(&mut frags.l);
        if frags.f[top as usize].other_end != bottom {
            join_chopped_fragments(ols, frags, bottom, top);
        } else if let Some(outline) = join_chopped_fragments(ols, frags, bottom, top) {
            let olch = ols.get(outline).children;
            child_it.mark_cycle_pt();
            while !child_it.cycled_list(&ols.links) {
                let child = child_it.data();
                if ols.less(child, outline) {
                    let c = child_it.extract(&mut ols.links);
                    ols.links.push_back(olch, c);
                }
                child_it.forward(&ols.links);
            }
            if ols.get(outline).bx.width() as f32 > pitch_error {
                dest_it.add_after_then_move(&mut ols.links, outline);
            }
        }
    }
    while !child_it.empty(&ols.links) {
        let c = child_it.extract(&mut ols.links);
        dest_it.add_after_then_move(&mut ols.links, c);
        child_it.forward(&ols.links);
    }
}

/// `join_chopped_fragments`
fn join_chopped_fragments(
    ols: &mut Outlines,
    frags: &mut Frags,
    bottom: u32,
    top: u32,
) -> Option<u32> {
    if frags.f[bottom as usize].other_end == top {
        let fr = if frags.f[bottom as usize].steps.is_none() {
            frags.f[top as usize].clone()
        } else {
            frags.f[bottom as usize].clone()
        };
        return frag_close(ols, &fr);
    }
    if frags.f[bottom as usize].steps.is_none() {
        let b2 = frags.f[bottom as usize].other_end;
        join_segments(frags, b2, top);
    } else {
        let t2 = frags.f[top as usize].other_end;
        join_segments(frags, t2, bottom);
    }
    let (toe, boe) = (
        frags.f[top as usize].other_end,
        frags.f[bottom as usize].other_end,
    );
    frags.f[toe as usize].other_end = boe;
    frags.f[boe as usize].other_end = toe;
    None
}

/// `join_segments`
fn join_segments(frags: &mut Frags, bottom: u32, top: u32) {
    let (tstart, tend, tsteps) = {
        let t = &frags.f[top as usize];
        (t.start, t.end, t.steps.clone().unwrap_or_default())
    };
    let bend = frags.f[bottom as usize].end;
    let mut fake_count = tstart.y - bend.y;
    let fake_step: u8 = if fake_count < 0 {
        fake_count = -fake_count;
        1
    } else {
        3
    };
    let b = &mut frags.f[bottom as usize];
    let s = b.steps.get_or_insert_with(Vec::new);
    s.extend(std::iter::repeat_n(fake_step, fake_count as usize));
    s.extend(tsteps);
    b.end = tend;
    let oe = b.other_end;
    frags.f[oe as usize].end = tend;
}

// ------------------------------------------------------------------ fixed_pitch_words
/// `fixed_pitch_words`: ROW from a fixed-pitch TO_ROW (NIL = empty).
pub fn fixed_pitch_words(h: &mut Heap, row: u32) -> u32 {
    let left_co = h.ols.links.new_list();
    let right_co = h.ols.links.new_list();
    let cblobs = h.cbl.new_list();
    let mut cblob_it = EIt::new(&h.cbl, cblobs);
    let words = h.ocr.werdl.new_list();
    let mut word_it = EIt::new(&h.ocr.werdl, words);
    let mut rep_words: Vec<u32> = std::mem::take(&mut h.rows[row as usize].rep_words);
    rep_words.reverse(); // to pop from the end
    let fixed_pitch = h.rows[row as usize].fixed_pitch;
    let bl = h.rows[row as usize].blobs;
    let mut box_it = EIt::new(&h.bbl, bl);
    let cells = h.rows[row as usize].char_cells.clone();
    let mut prev_x: i32 = -(i16::MAX as i32);
    let mut bol = true;
    let mut blanks: u8 = 0;
    let mut rep_left: i32 = match rep_words.last() {
        None => i16::MAX as i32,
        Some(&w) => h.werd_box(w).l,
    };
    if box_it.empty(&h.bbl) {
        return NIL;
    }
    let mut xstart0 = h.bb[box_it.data() as usize].bx.l;
    if rep_left < xstart0 {
        xstart0 = rep_left;
    }
    let _ = xstart0;
    if cells.len() < 2 {
        return NIL;
    }
    let mut prev_chop_coord = cells[0].x;
    let mut word = NIL;
    while rep_left < cells[0].x {
        word = add_repeated_word(
            h,
            &mut rep_words,
            &mut rep_left,
            &mut prev_chop_coord,
            &mut blanks,
            fixed_pitch,
            &mut word_it,
        );
    }
    // cell_it.mark_cycle_pt(); skipped if the first cell is not greater than prev_chop_coord
    let mut ci = 0usize;
    if prev_chop_coord >= cells[0].x {
        ci = 1;
    }
    let chop_err = TEXTORD_FP_CHOP_ERROR as f32 + 0.5;
    while ci < cells.len() {
        let chop_coord = cells[ci].x;
        while !box_it.empty(&h.bbl) && h.bb[box_it.data() as usize].bx.l <= chop_coord {
            let b = box_it.data();
            if h.bb[b as usize].bx.r > prev_x {
                prev_x = h.bb[b as usize].bx.r;
            }
            let e = box_it.extract(&mut h.bbl);
            split_to_blob(h, e, chop_coord, chop_err, left_co, right_co);
            box_it.forward(&h.bbl);
            while !box_it.empty(&h.bbl) && h.bb[box_it.data() as usize].cblob == NIL {
                box_it.extract(&mut h.bbl);
                box_it.forward(&h.bbl);
            }
        }
        if !h.ols.links.empty(right_co) && h.ols.links.empty(left_co) {
            split_to_blob(h, NIL, chop_coord, chop_err, left_co, right_co);
        }
        if !h.ols.links.empty(left_co) {
            let nb = new_cblob_from_outlines(h, left_co);
            cblob_it.add_after_then_move(&mut h.cbl, nb);
        } else {
            let new_blanks: u8 = if rep_left < chop_coord {
                if rep_left > prev_chop_coord {
                    (((rep_left - prev_chop_coord) as f32 / fixed_pitch) as f64 + 0.5).floor() as u8
                } else {
                    0
                }
            } else if chop_coord > prev_chop_coord {
                (((chop_coord - prev_chop_coord) as f32 / fixed_pitch) as f64 + 0.5).floor() as u8
            } else {
                0
            };
            if !cblob_it.empty(&h.cbl) {
                if blanks < 1 && word != NIL && !h.ocr.werds[word as usize].flag(W_REP_CHAR) {
                    blanks = 1;
                }
                word = h.new_werd(cblobs, blanks);
                cblob_it.set_to_list(&h.cbl, cblobs);
                h.ocr.werds[word as usize].set_flag(W_DONT_CHOP, true);
                word_it.add_after_then_move(&mut h.ocr.werdl, word);
                if bol {
                    h.ocr.werds[word as usize].set_flag(W_BOL, true);
                    bol = false;
                }
                blanks = new_blanks;
            } else {
                blanks = blanks.wrapping_add(new_blanks);
            }
            while rep_left < chop_coord {
                word = add_repeated_word(
                    h,
                    &mut rep_words,
                    &mut rep_left,
                    &mut prev_chop_coord,
                    &mut blanks,
                    fixed_pitch,
                    &mut word_it,
                );
            }
        }
        if prev_chop_coord < chop_coord {
            prev_chop_coord = chop_coord;
        }
        ci += 1;
    }
    if !cblob_it.empty(&h.cbl) {
        word = h.new_werd(cblobs, blanks);
        h.ocr.werds[word as usize].set_flag(W_DONT_CHOP, true);
        word_it.add_after_then_move(&mut h.ocr.werdl, word);
        if bol {
            h.ocr.werds[word as usize].set_flag(W_BOL, true);
        }
    }
    while !rep_words.is_empty() {
        add_repeated_word(
            h,
            &mut rep_words,
            &mut rep_left,
            &mut prev_chop_coord,
            &mut blanks,
            fixed_pitch,
            &mut word_it,
        );
    }
    let last = word_it.data();
    h.ocr.werds[last as usize].set_flag(W_EOL, true);
    let (kern, space) = (
        h.rows[row as usize].kern_size as i16 as i32,
        h.rows[row as usize].space_size as i16 as i32,
    );
    let real_row = h.new_ocr_row_from(row, kern, space);
    let wl = h.ocr.rows[real_row as usize].words;
    let mut wit = EIt::new(&h.ocr.werdl, wl);
    wit.add_list_after(&mut h.ocr.werdl, words);
    h.recalc_row_box(real_row);
    real_row
}

/// `new C_BLOB(&outline_list)` (the list is emptied)
pub fn new_cblob_from_outlines(h: &mut Heap, list: ListId) -> u32 {
    let dst = h.ols.links.new_list();
    let mut it = EIt::new(&h.ols.links, list);
    while !it.empty(&h.ols.links) {
        let o = it.extract(&mut h.ols.links);
        h.ols.position_outline_pub(o, dst);
        it.forward(&h.ols.links);
    }
    h.ols.check_inverse_flag_and_direction(dst);
    h.add_cblob(super::outline::CBlob { outlines: dst })
}

/// `add_repeated_word`
fn add_repeated_word(
    h: &mut Heap,
    rep: &mut Vec<u32>,
    rep_left: &mut i32,
    prev_chop_coord: &mut i32,
    blanks: &mut u8,
    pitch: f32,
    word_it: &mut EIt,
) -> u32 {
    if *rep_left > *prev_chop_coord {
        let nb = ((((*rep_left - *prev_chop_coord) as f32 / pitch) as f64 + 0.5).floor() as u8)
            as i16 as i32;
        *blanks = (*blanks as i32 + nb) as u8;
    }
    let word = rep.pop().expect("repeated word");
    *prev_chop_coord = h.werd_box(word).r;
    word_it.add_after_then_move(&mut h.ocr.werdl, word);
    h.ocr.werds[word as usize].blanks = *blanks;
    *rep_left = match rep.last() {
        None => i16::MAX as i32,
        Some(&w) => h.werd_box(w).l,
    };
    *blanks = 0;
    word
}
