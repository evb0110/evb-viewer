// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/underlin.cpp
//   (C) Copyright 1994, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! underlin.cpp port: `restore_underlined_blobs`, `most_overlapping_row`, `find_underlined_blobs`,
//! `vertical_cunderline_projection`.
#![allow(dead_code)]

use super::blobbox::Heap;
use super::elist::{EIt, NIL};
use super::fpchop::{TEXTORD_FP_CHOP_ERROR, new_cblob_from_outlines, split_to_blob};
use super::geom::{QSpline, Stats};
use super::outline::STEP_COORDS;

const TEXTORD_UNDERLINE_OFFSET: f64 = 0.1;

/// `restore_underlined_blobs`
pub fn restore_underlined_blobs(h: &mut Heap, tb: u32) {
    let (under, rl) = (
        h.to_blocks[tb as usize].underlines,
        h.to_blocks[tb as usize].rows,
    );
    if h.rowl.empty(rl) {
        return;
    }
    let residual = h.bbl.new_list();
    let mut ru_it = EIt::new(&h.bbl, residual);
    let left_co = h.ols.links.new_list();
    let right_co = h.ols.links.new_list();
    let mut under_it = EIt::new(&h.bbl, under);
    let chop_err = TEXTORD_FP_CHOP_ERROR as f32 + 0.5;
    under_it.mark_cycle_pt();
    while !under_it.cycled_list(&h.bbl) {
        let mut u_line = under_it.extract(&mut h.bbl);
        let blob_box = h.bb[u_line as usize].bx;
        let row = most_overlapping_row(h, rl, u_line);
        if row == NIL {
            return;
        }
        let xh = h.rows[row as usize].xheight;
        let bl = h.rows[row as usize].baseline.clone();
        let cells = find_underlined_blobs(h, u_line, &bl, xh, xh * TEXTORD_UNDERLINE_OFFSET as f32);
        for (cx, cy) in cells {
            let chop_coord = cx;
            if cy - chop_coord > TEXTORD_FP_CHOP_ERROR + 1 {
                split_to_blob(h, u_line, chop_coord, chop_err, left_co, right_co);
                if !h.ols.links.empty(left_co) {
                    let cb = new_cblob_from_outlines(h, left_co);
                    let nb = h.new_bbox(cb);
                    ru_it.add_after_then_move(&mut h.bbl, nb);
                }
                let chop_coord = cy;
                split_to_blob(h, NIL, chop_coord, chop_err, left_co, right_co);
                if !h.ols.links.empty(left_co) {
                    let cb = new_cblob_from_outlines(h, left_co);
                    let nb = h.new_bbox(cb);
                    h.row_insert_blob(row, nb);
                }
                u_line = NIL;
            }
        }
        if !h.ols.links.empty(right_co) {
            split_to_blob(h, NIL, blob_box.r, chop_err, left_co, right_co);
            if !h.ols.links.empty(left_co) {
                let cb = new_cblob_from_outlines(h, left_co);
                let nb = h.new_bbox(cb);
                ru_it.add_after_then_move(&mut h.bbl, nb);
            }
        }
        under_it.forward(&h.bbl);
    }
    if !ru_it.empty(&h.bbl) {
        ru_it.move_to_first(&h.bbl);
        ru_it.mark_cycle_pt();
        while !ru_it.cycled_list(&h.bbl) {
            let e = ru_it.extract(&mut h.bbl);
            under_it.add_after_then_move(&mut h.bbl, e);
            ru_it.forward(&h.bbl);
        }
    }
}

/// `most_overlapping_row` (underlin.cpp)
fn most_overlapping_row(h: &Heap, rl: u32, blob: u32) -> u32 {
    let bb = h.bb[blob as usize].bx;
    let x = ((bb.l + bb.r) / 2) as i16 as i32;
    let mut row_it = EIt::new(&h.rowl, rl);
    let mut best_row = NIL;
    let mut bestover = -(i32::MAX as f32);
    if row_it.empty(&h.rowl) {
        return NIL;
    }
    let mut row = row_it.data();
    row_it.mark_cycle_pt();
    let yat = |r: u32| h.rows[r as usize].baseline.y(x as f64);
    while yat(row) + h.rows[row as usize].descdrop as f64 > bb.t as f64
        && !row_it.cycled_list(&h.rowl)
    {
        best_row = row;
        bestover = (bb.t as f64 - yat(row) + h.rows[row as usize].descdrop as f64) as f32;
        row_it.forward(&h.rowl);
        row = row_it.data();
    }
    while yat(row) + h.rows[row as usize].xheight as f64 + h.rows[row as usize].ascrise as f64
        >= bb.b as f64
        && !row_it.cycled_list(&h.rowl)
    {
        let r = &h.rows[row as usize];
        let mut overlap = (yat(row) + r.xheight as f64 + r.ascrise as f64) as f32;
        if (bb.t as f32) < overlap {
            overlap = bb.t as f32;
        }
        if bb.b as f64 > yat(row) + r.descdrop as f64 {
            overlap -= bb.b as f32;
        } else {
            overlap = (overlap as f64 - (yat(row) + r.descdrop as f64)) as f32;
        }
        if overlap > bestover {
            bestover = overlap;
            best_row = row;
        }
        row_it.forward(&h.rowl);
        row = row_it.data();
    }
    let r = &h.rows[row as usize];
    if bestover < 0.0
        && yat(row) + r.xheight as f64 + r.ascrise as f64 - bb.b as f64 > bestover as f64
    {
        best_row = row;
    }
    best_row
}

/// `find_underlined_blobs`: the cut cells as (x, y) pairs
fn find_underlined_blobs(
    h: &Heap,
    u_line: u32,
    baseline: &QSpline,
    xheight: f32,
    baseline_offset: f32,
) -> Vec<(i32, i32)> {
    let bb = h.bb[u_line as usize].bx;
    let mut upper = Stats::new(bb.l, bb.r);
    let mut middle = Stats::new(bb.l, bb.r);
    let mut lower = Stats::new(bb.l, bb.r);
    let cb = h.bb[u_line as usize].cblob;
    for o in h.cblob_outlines(cb) {
        vertical_cunderline_projection(
            h,
            o,
            baseline,
            xheight,
            baseline_offset,
            &mut lower,
            &mut middle,
            &mut upper,
        );
    }
    let mut cells = Vec::new();
    let mut x = bb.l;
    while x < bb.r {
        if middle.pile_count(x) > 0 {
            let mut y = x + 1;
            while y < bb.r && middle.pile_count(y) > 0 {
                y += 1;
            }
            cells.push((x, y));
            x = y;
        }
        x += 1;
    }
    cells
}

fn vertical_cunderline_projection(
    h: &Heap,
    o: u32,
    baseline: &QSpline,
    xheight: f32,
    baseline_offset: f32,
    lower: &mut Stats,
    middle: &mut Stats,
    upper: &mut Stats,
) {
    let ol = h.ols.get(o);
    let mut pos = ol.start;
    let length = ol.steps.len() as i16 as i32;
    for si in 0..length.max(0) as usize {
        let st = STEP_COORDS[ol.steps[si] as usize];
        if st.x > 0 {
            let lower_y =
                (baseline.y(pos.x as f64) + baseline_offset as f64 + 0.5).floor() as i16 as i32;
            let upper_y = (baseline.y(pos.x as f64) + baseline_offset as f64 + xheight as f64 + 0.5)
                .floor() as i16 as i32;
            if pos.y >= lower_y {
                lower.add(pos.x, -lower_y);
                if pos.y >= upper_y {
                    middle.add(pos.x, lower_y - upper_y);
                    upper.add(pos.x, upper_y - pos.y);
                } else {
                    middle.add(pos.x, lower_y - pos.y);
                }
            } else {
                lower.add(pos.x, -pos.y);
            }
        } else if st.x < 0 {
            let lower_y = (baseline.y((pos.x - 1) as f64) + baseline_offset as f64 + 0.5).floor()
                as i16 as i32;
            let upper_y =
                (baseline.y((pos.x - 1) as f64) + baseline_offset as f64 + xheight as f64 + 0.5)
                    .floor() as i16 as i32;
            if pos.y >= lower_y {
                lower.add(pos.x - 1, lower_y);
                if pos.y >= upper_y {
                    middle.add(pos.x - 1, upper_y - lower_y);
                    upper.add(pos.x - 1, pos.y - upper_y);
                } else {
                    middle.add(pos.x - 1, pos.y - lower_y);
                }
            } else {
                lower.add(pos.x - 1, pos.y);
            }
        }
        pos += st;
    }
    for c in h.ols.links.ids(ol.children) {
        vertical_cunderline_projection(
            h,
            c,
            baseline,
            xheight,
            baseline_offset,
            lower,
            middle,
            upper,
        );
    }
}
