// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/makerow.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! makerow.cpp port: row creation (`make_rows`, `make_single_row`, `assign_blobs_to_rows`,
//! `most_overlapping_row`, `cleanup_rows_making`, dropout row deletion, `expand_rows`, `compute_row_stats`),
//! x-height (`compute_block_xheight`, `compute_row_xheight`, `compute_xheight_from_modes`,
//! `compute_row_descdrop`, `correct_row_xheight`), `separate_underlines`, `pre_associate_blobs`,
//! `make_spline_rows` (`make_baseline_spline`, `segment_baseline`), `mark_repeated_chars`.
//! float/double distinctions are the same as C++ (CCStruct ratios are double, all TO_ROW fields float).
#![allow(dead_code)]
#![allow(unused_assignments)]
#![allow(clippy::too_many_arguments)]

use super::blobbox::{
    FlowType, Heap, K_ASCENDER_FRACTION, K_DESCENDER_FRACTION, K_XHEIGHT_CAP_RATIO,
    K_XHEIGHT_FRACTION,
};
use super::elist::{EIt, ListId, NIL};
use super::geom::{DetLineFit, FCoord, ICoord, QSpline, Stats, TBox};

pub const TEXTORD_MIN_XHEIGHT: i32 = 10;
const TEXTORD_SKEW_ILE: f64 = 0.5;
const TEXTORD_SKEW_LAG: f64 = 0.02;
const TEXTORD_SKEWSMOOTH_OFFSET: i32 = 4;
const TEXTORD_SKEWSMOOTH_OFFSET2: i32 = 1;
const TEXTORD_LINESPACE_IQRLIMIT: f64 = 0.2;
const TEXTORD_OVERLAP_X: f64 = 0.375;
const TEXTORD_EXPANSION_FACTOR: f64 = 1.0;
const TEXTORD_OCCUPANCY_THRESHOLD: f64 = 0.4;
const TEXTORD_EXCESS_BLOBSIZE: f64 = 1.3;
pub const TEXTORD_SPLINE_MINBLOBS: i32 = 8;
pub const TEXTORD_SPLINE_MEDIANWIN: i32 = 6;
const TEXTORD_SPLINE_SHIFT_FRACTION: f64 = 0.02;
const TEXTORD_UNDERLINE_WIDTH: f64 = 2.0;
pub const TEXTORD_MIN_BLOB_HEIGHT_FRACTION: f64 = 0.75;
const TEXTORD_MAX_BLOB_OVERLAPS: i32 = 4;
const TEXTORD_CHOP_WIDTH: f64 = 1.5;
const TEXTORD_MINXH: f64 = 0.25;
const TEXTORD_XHEIGHT_MODE_FRACTION: f64 = 0.4;
const TEXTORD_ASCHEIGHT_MODE_FRACTION: f64 = 0.08;
const TEXTORD_DESCHEIGHT_MODE_FRACTION: f64 = 0.08;
const TEXTORD_ASCX_RATIO_MIN: f64 = 1.25;
const TEXTORD_ASCX_RATIO_MAX: f64 = 1.8;
const TEXTORD_DESCX_RATIO_MIN: f64 = 0.25;
const TEXTORD_DESCX_RATIO_MAX: f64 = 0.6;
const TEXTORD_XHEIGHT_ERROR_MARGIN: f64 = 0.1;
const TEXTORD_UNDERLINE_THRESHOLD: f64 = 0.5;
const MAX_HEIGHT_MODES: usize = 12;
const K_MIN_LEADER_COUNT: i32 = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Overlap {
    Assign,
    Reject,
    NewRow,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowCategory {
    AscendersFound,
    DescendersFound,
    Unknown,
    Invalid,
}

fn sort_blobs_x(h: &mut Heap, l: ListId) {
    // boxes are read in place (the sort only relinks the list)
    let bb = &h.bb;
    h.bbl.sort(l, |a, b| {
        let (la, lb) = (bb[a as usize].bx.l, bb[b as usize].bx.l);
        if la < lb {
            -1
        } else if la > lb {
            1
        } else {
            0
        }
    });
}

// ------------------------------------------------------------------ make_rows
/// `make_rows` (page list with a single TO_BLOCK): returns: page skew (port_m).
pub fn make_rows(h: &mut Heap, tbs: &[u32]) -> f32 {
    for &tb in tbs {
        make_initial_textrows(h, tb);
    }
    let (port_m, _) = compute_page_skew(h, tbs);
    for &tb in tbs {
        cleanup_rows_making(h, tb, port_m);
    }
    port_m
}

/// `make_initial_textrows`
pub fn make_initial_textrows(h: &mut Heap, tb: u32) {
    assign_blobs_to_rows(h, tb, None, 0, true, true);
    let rl = h.to_blocks[tb as usize].rows;
    for r in h.rowl.ids(rl) {
        fit_lms_line(h, r);
    }
}

/// `fit_lms_line`
pub fn fit_lms_line(h: &mut Heap, row: u32) {
    let mut lms = DetLineFit::default();
    for b in h.bbl.ids(h.rows[row as usize].blobs) {
        let bx = h.bb[b as usize].bx;
        lms.add(ICoord::new((bx.l + bx.r) / 2, bx.b));
    }
    let (err, m, c) = lms.fit_mc();
    h.rows[row as usize].set_line(m, c, err as f32);
}

/// `compute_page_skew`: (page_m, page_err)
pub fn compute_page_skew(h: &Heap, tbs: &[u32]) -> (f32, f32) {
    let mut row_count = 0;
    let mut blob_count = 0;
    for &tb in tbs {
        if !h.ocr.blocks[h.to_blocks[tb as usize].block as usize].is_text() {
            continue;
        }
        let rl = h.to_blocks[tb as usize].rows;
        row_count += h.rowl.length(rl);
        for r in h.rowl.ids(rl) {
            blob_count += h.bbl.length(h.rows[r as usize].blobs);
        }
    }
    if row_count == 0 {
        return (0.0, 0.0);
    }
    let mut gradients = vec![0f32; blob_count as usize];
    let mut errors = vec![0f32; blob_count as usize];
    let mut row_index = 0usize;
    for &tb in tbs {
        if !h.ocr.blocks[h.to_blocks[tb as usize].block as usize].is_text() {
            continue;
        }
        for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
            let row = &h.rows[r as usize];
            let mut bc = h.bbl.length(row.blobs);
            let mut row_err = row.error.ceil() as i32;
            if row_err <= 0 {
                row_err = 1;
            }
            // textord_biased_skewcalc
            bc /= row_err;
            bc /= row_err;
            while bc > 0 {
                gradients[row_index] = row.m;
                errors[row_index] = row.error;
                row_index += 1;
                bc -= 1;
            }
        }
    }
    if row_index == 0 {
        for &tb in tbs {
            if !h.ocr.blocks[h.to_blocks[tb as usize].block as usize].is_text() {
                continue;
            }
            for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
                let row = &h.rows[r as usize];
                gradients[row_index] = row.m;
                errors[row_index] = row.error;
                row_index += 1;
            }
        }
    }
    let row_count = row_index;
    let ri = (row_count as f64 * TEXTORD_SKEW_ILE) as usize;
    gradients.truncate(row_count);
    super::sort::nth_element(&mut gradients, ri, |a, b| a < b);
    let page_m = gradients[ri];
    errors.truncate(row_count);
    super::sort::nth_element(&mut errors, ri, |a, b| a < b);
    (page_m, errors[ri])
}

/// `cleanup_rows_making`
pub fn cleanup_rows_making(h: &mut Heap, tb: u32, gradient: f32) {
    let block_edge = h.ocr.blocks[h.to_blocks[tb as usize].block as usize].bx.l;
    fit_parallel_rows(h, tb, gradient, block_edge);
    delete_non_dropout_rows(h, tb, gradient);
    expand_rows(h, tb, gradient);
    let (blobs, rl, large, noise, small) = {
        let b = &h.to_blocks[tb as usize];
        (b.blobs, b.rows, b.large_blobs, b.noise_blobs, b.small_blobs)
    };
    {
        let mut blob_it = EIt::new(&h.bbl, blobs);
        for r in h.rowl.ids(rl) {
            let rb = h.rows[r as usize].blobs;
            blob_it.add_list_after(&mut h.bbl, rb);
        }
    }
    assign_blobs_to_rows(h, tb, Some(gradient), 1, false, false);
    {
        let mut blob_it = EIt::new(&h.bbl, blobs);
        blob_it.add_list_after(&mut h.bbl, large);
    }
    assign_blobs_to_rows(h, tb, Some(gradient), 2, true, true);
    {
        let mut blob_it = EIt::new(&h.bbl, blobs);
        blob_it.add_list_after(&mut h.bbl, noise);
        blob_it.add_list_after(&mut h.bbl, small);
    }
    assign_blobs_to_rows(h, tb, Some(gradient), 3, false, false);
}

/// `delete_non_dropout_rows`
pub fn delete_non_dropout_rows(h: &mut Heap, tb: u32, gradient: f32) {
    let rl = h.to_blocks[tb as usize].rows;
    let blobs = h.to_blocks[tb as usize].blobs;
    if h.rowl.empty(rl) {
        return;
    }
    let block_box = deskew_block_coords(h, tb, gradient);
    let mut min_y = block_box.b - 1;
    let mut max_y = block_box.t + 1;
    for r in h.rowl.ids(rl) {
        let li = h.rows[r as usize].y_origin.floor() as i32;
        if li <= min_y {
            min_y = li - 1;
        }
        if li >= max_y {
            max_y = li + 1;
        }
    }
    let line_count = max_y - min_y + 1;
    if line_count <= 0 {
        return;
    }
    let mut deltas = vec![0i32; line_count as usize];
    let mut occupation = vec![0i32; line_count as usize];
    compute_line_occupation(h, tb, gradient, min_y, max_y, &mut occupation, &mut deltas);
    let ls = h.to_blocks[tb as usize].line_spacing;
    compute_occupation_threshold(
        (ls as f64 * (K_DESCENDER_FRACTION + K_ASCENDER_FRACTION)).ceil() as i32,
        (ls as f64 * (K_XHEIGHT_FRACTION + K_ASCENDER_FRACTION)).ceil() as i32,
        max_y - min_y + 1,
        &occupation,
        &mut deltas,
    );
    compute_dropout_distances(&occupation, &mut deltas, line_count);
    let mut row_it = EIt::new(&h.rowl, rl);
    let mut blob_it = EIt::new(&h.bbl, blobs);
    row_it.mark_cycle_pt();
    while !row_it.cycled_list(&h.rowl) {
        let row = row_it.data();
        let line_index = h.rows[row as usize].y_origin.floor() as i32;
        let distance = deltas[(line_index - min_y) as usize];
        if find_best_dropout_row(h, row, distance, ls / 2.0, line_index, &row_it) {
            let rb = h.rows[row as usize].blobs;
            blob_it.add_list_after(&mut h.bbl, rb);
            row_it.extract(&mut h.rowl);
        }
        row_it.forward(&h.rowl);
    }
    row_it.mark_cycle_pt();
    while !row_it.cycled_list(&h.rowl) {
        let rb = h.rows[row_it.data() as usize].blobs;
        blob_it.add_list_after(&mut h.bbl, rb);
        row_it.forward(&h.rowl);
    }
}

/// `find_best_dropout_row`
fn find_best_dropout_row(
    h: &Heap,
    row: u32,
    distance: i32,
    dist_limit: f32,
    line_index: i32,
    row_it: &EIt,
) -> bool {
    let (row_inc, abs_dist) = if distance < 0 {
        (1i32, -distance)
    } else {
        (-1i32, distance)
    };
    if abs_dist as f32 > dist_limit {
        return true;
    }
    if (distance < 0 && !row_it.at_last(&h.rowl)) || (distance >= 0 && !row_it.at_first(&h.rowl)) {
        let mut row_offset = row_inc;
        let len = row_it.length(&h.rowl);
        loop {
            let next_row = row_it.data_relative(&h.rowl, row_offset);
            let next_index = h.rows[next_row as usize].y_origin.floor() as i32;
            if (distance < 0
                && next_index < line_index
                && next_index > line_index + distance + distance)
                || (distance >= 0
                    && next_index > line_index
                    && next_index < line_index + distance + distance)
            {
                return true;
            } else if (next_index == line_index || next_index == line_index + distance + distance)
                && h.rows[row as usize].credibility <= h.rows[next_row as usize].credibility
            {
                return true;
            }
            row_offset += row_inc;
            if !((next_index == line_index || next_index == line_index + distance + distance)
                && row_offset < len)
            {
                break;
            }
        }
    }
    false
}

/// `deskew_block_coords`
fn deskew_block_coords(h: &Heap, tb: u32, gradient: f32) -> TBox {
    let length = (gradient * gradient + 1.0).sqrt();
    let rotation = FCoord::new(1.0 / length, -gradient / length);
    let mut result = TBox::NULL;
    for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
        for b in h.bbl.ids(h.rows[r as usize].blobs) {
            let mut bx = h.bb[b as usize].bx;
            bx.rotate(rotation);
            result.add(&bx);
        }
    }
    result
}

/// `compute_line_occupation`
fn compute_line_occupation(
    h: &Heap,
    tb: u32,
    gradient: f32,
    min_y: i32,
    max_y: i32,
    occupation: &mut [i32],
    deltas: &mut [i32],
) {
    let line_count = (max_y - min_y + 1) as usize;
    let length = (gradient * gradient + 1.0).sqrt();
    let rotation = FCoord::new(1.0 / length, -gradient / length);
    deltas[..line_count].iter_mut().for_each(|d| *d = 0);
    for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
        for b in h.bbl.ids(h.rows[r as usize].blobs) {
            let mut bx = h.bb[b as usize].bx;
            bx.rotate(rotation);
            let width = bx.r - bx.l;
            deltas[(bx.b - min_y) as usize] += width;
            deltas[(bx.t - min_y) as usize] -= width;
        }
    }
    occupation[0] = deltas[0];
    for i in 1..line_count {
        occupation[i] = occupation[i - 1] + deltas[i];
    }
}

/// `compute_occupation_threshold`
fn compute_occupation_threshold(
    low_window: i32,
    high_window: i32,
    line_count: i32,
    occupation: &[i32],
    thresholds: &mut [i32],
) {
    let divisor = ((low_window + high_window) as f64 / TEXTORD_OCCUPANCY_THRESHOLD).ceil() as i32;
    let mut line_index: i32;
    let mut sum: i32;
    let mut min_occ: i32;
    let o = |i: i32| occupation[i as usize];
    if low_window + high_window < line_count {
        sum = 0;
        let mut high_index = 0;
        while high_index < low_window {
            sum += o(high_index);
            high_index += 1;
        }
        let mut low_index = 0;
        while low_index < high_window {
            sum += o(high_index);
            low_index += 1;
            high_index += 1;
        }
        min_occ = o(0);
        let mut min_index = 0;
        for ti in 1..high_index {
            if o(ti) <= min_occ {
                min_occ = o(ti);
                min_index = ti;
            }
        }
        line_index = 0;
        while line_index < low_window {
            thresholds[line_index as usize] = (sum - min_occ) / divisor + min_occ;
            line_index += 1;
        }
        let mut low_index = 0;
        while high_index < line_count {
            sum -= o(low_index);
            sum += o(high_index);
            if o(high_index) <= min_occ {
                min_occ = o(high_index);
                min_index = high_index;
            }
            if min_index <= low_index {
                min_occ = o(low_index + 1);
                min_index = low_index + 1;
                let mut ti = low_index + 2;
                while ti <= high_index {
                    if o(ti) <= min_occ {
                        min_occ = o(ti);
                        min_index = ti;
                    }
                    ti += 1;
                }
            }
            thresholds[line_index as usize] = (sum - min_occ) / divisor + min_occ;
            line_index += 1;
            low_index += 1;
            high_index += 1;
        }
    } else {
        min_occ = o(0);
        sum = 0;
        for low_index in 0..line_count {
            if o(low_index) < min_occ {
                min_occ = o(low_index);
            }
            sum += o(low_index);
        }
        line_index = 0;
    }
    while line_index < line_count {
        thresholds[line_index as usize] = (sum - min_occ) / divisor + min_occ;
        line_index += 1;
    }
}

/// `compute_dropout_distances`
fn compute_dropout_distances(occupation: &[i32], thresholds: &mut [i32], line_count: i32) {
    let mut distance = -line_count;
    let mut line_index = 0i32;
    loop {
        let mut prev_threshold;
        loop {
            distance -= 1;
            prev_threshold = thresholds[line_index as usize];
            thresholds[line_index as usize] = distance;
            line_index += 1;
            if !(line_index < line_count
                && (occupation[line_index as usize] < thresholds[line_index as usize]
                    || occupation[(line_index - 1) as usize] >= prev_threshold))
            {
                break;
            }
        }
        if line_index < line_count {
            let mut back_index = line_index - 1;
            let mut next_dist = 1;
            while next_dist < -distance && back_index >= 0 {
                thresholds[back_index as usize] = next_dist;
                back_index -= 1;
                next_dist += 1;
                distance += 1;
            }
            distance = 1;
        }
        if line_index >= line_count {
            break;
        }
    }
}

/// `expand_rows`
pub fn expand_rows(h: &mut Heap, tb: u32, gradient: f32) {
    let rl = h.to_blocks[tb as usize].rows;
    adjust_row_limits(h, tb);
    // textord_new_initial_xheight
    if h.rowl.empty(rl) {
        return;
    }
    compute_row_stats(h, tb);
    assign_blobs_to_rows(h, tb, Some(gradient), 4, true, false);
    if h.rowl.empty(rl) {
        return;
    }
    let block_edge = h.ocr.blocks[h.to_blocks[tb as usize].block as usize].bx.l;
    fit_parallel_rows(h, tb, gradient, block_edge);
    let line_size = h.to_blocks[tb as usize].line_size;
    let mut row_it = EIt::new(&h.rowl, rl);
    row_it.move_to_last(&h.rowl);
    loop {
        let row = row_it.data();
        let mut y_max = h.rows[row as usize].y_max;
        let mut y_min = h.rows[row as usize].y_min;
        let icp = h.rows[row as usize].y_origin;
        let mut y_bottom = (icp as f64
            - line_size as f64 * TEXTORD_EXPANSION_FACTOR * K_DESCENDER_FRACTION)
            as f32;
        let mut y_top = (icp as f64
            + line_size as f64
                * TEXTORD_EXPANSION_FACTOR
                * (K_XHEIGHT_FRACTION + K_ASCENDER_FRACTION)) as f32;
        if y_min > y_bottom {
            let mut swallowed_row = true;
            while swallowed_row && !row_it.at_last(&h.rowl) {
                swallowed_row = false;
                let test_row = row_it.data_relative(&h.rowl, 1);
                if h.rows[test_row as usize].y_max > y_bottom {
                    if h.rows[test_row as usize].y_min > y_bottom {
                        row_it.forward(&h.rowl);
                        let (rb, tb2) =
                            (h.rows[row as usize].blobs, h.rows[test_row as usize].blobs);
                        let mut blob_it = EIt::new(&h.bbl, rb);
                        blob_it.add_list_after(&mut h.bbl, tb2);
                        row_it.extract(&mut h.rowl);
                        row_it.backward(&h.rowl);
                        swallowed_row = true;
                    } else if h.rows[test_row as usize].y_max < y_min {
                        y_bottom = h.rows[test_row as usize].y_max;
                    } else {
                        y_bottom = y_min;
                    }
                }
            }
            y_min = y_bottom;
        }
        if y_max < y_top {
            let mut swallowed_row = true;
            while swallowed_row && !row_it.at_first(&h.rowl) {
                swallowed_row = false;
                let test_row = row_it.data_relative(&h.rowl, -1);
                if h.rows[test_row as usize].y_min < y_top {
                    if h.rows[test_row as usize].y_max < y_top {
                        row_it.backward(&h.rowl);
                        let (rb, tb2) =
                            (h.rows[row as usize].blobs, h.rows[test_row as usize].blobs);
                        let mut blob_it = EIt::new(&h.bbl, rb);
                        blob_it.add_list_after(&mut h.bbl, tb2);
                        row_it.extract(&mut h.rowl);
                        row_it.forward(&h.rowl);
                        swallowed_row = true;
                    } else if h.rows[test_row as usize].y_min < y_max {
                        y_top = h.rows[test_row as usize].y_min;
                    } else {
                        y_top = y_max;
                    }
                }
            }
            y_max = y_top;
        }
        h.rows[row as usize].set_limits(y_min, y_max);
        row_it.backward(&h.rowl);
        if row_it.at_last(&h.rowl) {
            break;
        }
    }
}

/// `adjust_row_limits`
fn adjust_row_limits(h: &mut Heap, tb: u32) {
    for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
        let row = &mut h.rows[r as usize];
        let mut size = row.y_max - row.y_min;
        size = (size as f64 / (K_XHEIGHT_FRACTION + K_ASCENDER_FRACTION + K_DESCENDER_FRACTION))
            as f32;
        let ymax = (size as f64 * (K_XHEIGHT_FRACTION + K_ASCENDER_FRACTION)) as f32;
        let ymin = (-size as f64 * K_DESCENDER_FRACTION) as f32;
        let icp = row.y_origin;
        row.set_limits(icp + ymin, icp + ymax);
        row.merged = false;
    }
}

/// `compute_row_stats`
fn compute_row_stats(h: &mut Heap, tb: u32) {
    let rl = h.to_blocks[tb as usize].rows;
    let rowcount = h.rowl.length(rl) as i16 as usize;
    let mut rows: Vec<u32> = Vec::with_capacity(rowcount);
    let mut prev_row = NIL;
    let mut row_it = EIt::new(&h.rowl, rl);
    row_it.move_to_last(&h.rowl);
    loop {
        let row = row_it.data();
        if prev_row != NIL {
            rows.push(prev_row);
            let mut sp = h.rows[row as usize].y_origin - h.rows[prev_row as usize].y_origin;
            if sp < 0.1 && sp > -0.1 {
                sp = 0.0;
            }
            h.rows[prev_row as usize].spacing = sp;
        }
        prev_row = row;
        row_it.backward(&h.rowl);
        if row_it.at_last(&h.rowl) {
            break;
        }
    }
    let ls = h.to_blocks[tb as usize].line_spacing;
    h.to_blocks[tb as usize].key_row = prev_row;
    h.to_blocks[tb as usize].baseline_offset = fmodf(h.rows[prev_row as usize].para_c, ls);
    let rowcount = rows.len();
    if rowcount > 0 {
        let spacing: Vec<f32> = h.rows.iter().map(|r| r.spacing).collect();
        let cmp = |a: &u32, b: &u32| spacing[*a as usize] < spacing[*b as usize];
        let ri = rowcount * 3 / 4;
        super::sort::nth_element(&mut rows, ri, cmp);
        let mut iqr = spacing[rows[ri] as usize];
        let ri = rowcount / 4;
        super::sort::nth_element(&mut rows, ri, cmp);
        iqr -= spacing[rows[ri] as usize];
        let ri = rowcount / 2;
        super::sort::nth_element(&mut rows, ri, cmp);
        let key = rows[ri];
        h.to_blocks[tb as usize].key_row = key;
        let ksp = spacing[key as usize];
        let b = &mut h.to_blocks[tb as usize];
        if rowcount > 2 && (iqr as f64) < ksp as f64 * TEXTORD_LINESPACE_IQRLIMIT {
            // textord_new_initial_xheight
            if ksp < b.line_spacing {
                b.line_size = ksp;
            } else {
                b.line_size = b.line_spacing;
            }
            if b.line_size < TEXTORD_MIN_XHEIGHT as f32 {
                b.line_size = TEXTORD_MIN_XHEIGHT as f32;
            }
            b.line_spacing = ksp;
            b.max_blob_size = (b.line_spacing as f64 * TEXTORD_EXCESS_BLOBSIZE) as f32;
        }
        let ls = b.line_spacing;
        b.baseline_offset = fmodf(h.rows[key as usize].y_origin, ls);
    }
}

fn fmodf(a: f32, b: f32) -> f32 {
    a % b
}

// ------------------------------------------------------------------ assign_blobs_to_rows
/// `assign_blobs_to_rows`
pub fn assign_blobs_to_rows(
    h: &mut Heap,
    tb: u32,
    gradient: Option<f32>,
    _pass: i32,
    reject_misses: bool,
    make_new_rows: bool,
) {
    let (blobs, rl, line_size, line_spacing, max_blob_size, block) = {
        let b = &h.to_blocks[tb as usize];
        (
            b.blobs,
            b.rows,
            b.line_size,
            b.line_spacing,
            b.max_blob_size,
            b.block,
        )
    };
    let bbox = h.ocr.blocks[block as usize].bx;
    let mut g_length = 1.0f32;
    if let Some(g) = gradient {
        g_length = (1.0 + g * g).sqrt();
    }
    sort_blobs_x(h, blobs);
    let mut blob_it = EIt::new(&h.bbl, blobs);
    let mut row_it = EIt::new(&h.rowl, rl);
    let mut smooth_factor = 1.0f32;
    let mut block_skew = 0.0f32;
    let mut row_count = row_it.length(&h.rowl) as i16 as i32;
    let left_x: i32 = if !blob_it.empty(&h.bbl) {
        h.bb[blob_it.data() as usize].bx.l
    } else {
        bbox.l
    } as i16 as i32;
    let mut last_x = left_x;
    let mut dest_row = NIL;
    blob_it.mark_cycle_pt();
    while !blob_it.cycled_list(&h.bbl) {
        let blob = blob_it.data();
        let bx = h.bb[blob as usize].bx;
        if let Some(g) = gradient {
            block_skew = (1.0 - 1.0 / g_length) * bx.b as f32 + g / g_length * bx.l as f32;
        } else if (bx.l - last_x) as f32 > line_size / 2.0
            && (last_x - left_x) as f32 > line_size * 2.0
        {
            block_skew *= (bx.l - left_x) as f32 / (last_x - left_x) as f32;
        }
        last_x = bx.l as i16 as i32;
        let top = bx.t as f32 - block_skew;
        let bottom = bx.b as f32 - block_skew;
        let mut overlap_result;
        if !row_it.empty(&h.rowl) {
            row_it.move_to_first(&h.rowl);
            while !row_it.at_last(&h.rowl) && h.rows[row_it.data() as usize].y_min > top {
                row_it.forward(&h.rowl);
            }
            let row = row_it.data();
            if h.rows[row as usize].y_min <= top && h.rows[row as usize].y_max >= bottom {
                let (res, best) = most_overlapping_row(h, &mut row_it, row, top, bottom, line_size);
                dest_row = best;
                overlap_result = res;
                if overlap_result == Overlap::NewRow && !reject_misses {
                    overlap_result = Overlap::Assign;
                }
            } else {
                overlap_result = Overlap::NewRow;
                if !make_new_rows {
                    let near_dist = h.rows[row_it.data_relative(&h.rowl, -1) as usize].y_min - top;
                    let rmin = h.rows[row as usize].y_min;
                    if bottom < rmin {
                        if (rmin - bottom) as f64
                            <= (line_spacing - line_size) as f64 * K_DESCENDER_FRACTION
                        {
                            overlap_result = Overlap::Assign;
                            dest_row = row;
                        }
                    } else if near_dist > 0.0 && near_dist < bottom - h.rows[row as usize].y_max {
                        row_it.backward(&h.rowl);
                        dest_row = row_it.data();
                        if (h.rows[dest_row as usize].y_min - bottom) as f64
                            <= (line_spacing - line_size) as f64 * K_DESCENDER_FRACTION
                        {
                            overlap_result = Overlap::Assign;
                        }
                    } else if (top - h.rows[row as usize].y_max) as f64
                        <= (line_spacing - line_size) as f64
                            * (TEXTORD_OVERLAP_X + K_ASCENDER_FRACTION)
                    {
                        overlap_result = Overlap::Assign;
                        dest_row = row;
                    }
                }
            }
            if overlap_result == Overlap::Assign {
                let e = blob_it.extract(&mut h.bbl);
                h.row_add_blob(dest_row, e, top, bottom, line_size);
            }
            if overlap_result == Overlap::NewRow {
                if make_new_rows && top - bottom < max_blob_size {
                    let e = blob_it.extract(&mut h.bbl);
                    dest_row = h.new_row(e, top, bottom, line_size);
                    row_count += 1;
                    if bottom > h.rows[row_it.data() as usize].y_min {
                        row_it.add_before_then_move(&mut h.rowl, dest_row);
                    } else {
                        row_it.add_after_then_move(&mut h.rowl, dest_row);
                    }
                    smooth_factor = (1.0
                        / (row_count as f64 * TEXTORD_SKEW_LAG + TEXTORD_SKEWSMOOTH_OFFSET as f64))
                        as f32;
                } else {
                    overlap_result = Overlap::Reject;
                }
            }
        } else if make_new_rows && top - bottom < max_blob_size {
            overlap_result = Overlap::NewRow;
            let e = blob_it.extract(&mut h.bbl);
            dest_row = h.new_row(e, top, bottom, line_size);
            row_count += 1;
            row_it.add_after_then_move(&mut h.rowl, dest_row);
            smooth_factor = (1.0
                / (row_count as f64 * TEXTORD_SKEW_LAG + TEXTORD_SKEWSMOOTH_OFFSET2 as f64))
                as f32;
        } else {
            overlap_result = Overlap::Reject;
        }
        if overlap_result != Overlap::Reject {
            while !row_it.at_first(&h.rowl)
                && h.rows[row_it.data() as usize].y_min
                    > h.rows[row_it.data_relative(&h.rowl, -1) as usize].y_min
            {
                let r = row_it.extract(&mut h.rowl);
                row_it.backward(&h.rowl);
                row_it.add_before_then_move(&mut h.rowl, r);
            }
            while !row_it.at_last(&h.rowl)
                && h.rows[row_it.data() as usize].y_min
                    < h.rows[row_it.data_relative(&h.rowl, 1) as usize].y_min
            {
                let r = row_it.extract(&mut h.rowl);
                row_it.forward(&h.rowl);
                row_it.add_after_then_move(&mut h.rowl, r);
            }
            let dbl = h.rows[dest_row as usize].blobs;
            let mut added = EIt::new(&h.bbl, dbl);
            added.move_to_last(&h.bbl);
            let prev_box = h.bb[added.data_relative(&h.bbl, -1) as usize].bx;
            if h.bbl.singleton(dbl) || !prev_box.major_x_overlap(&bx) {
                block_skew = (1.0 - smooth_factor) * block_skew
                    + smooth_factor * (bx.b as f32 - h.rows[dest_row as usize].initial_y_min);
            }
        }
        blob_it.forward(&h.bbl);
    }
    row_it.mark_cycle_pt();
    while !row_it.cycled_list(&h.rowl) {
        if h.bbl.empty(h.rows[row_it.data() as usize].blobs) {
            row_it.extract(&mut h.rowl);
        }
        row_it.forward(&h.rowl);
    }
}

/// `most_overlapping_row`: (result, best row); `row_it` points at the best row.
fn most_overlapping_row(
    h: &mut Heap,
    row_it: &mut EIt,
    start_row: u32,
    top: f32,
    bottom: f32,
    rowsize: f32,
) -> (Overlap, u32) {
    let mut result = Overlap::Assign;
    let mut row = start_row;
    let mut bestover = top - bottom;
    if top > h.rows[row as usize].y_max {
        bestover -= top - h.rows[row as usize].y_max;
    }
    if bottom < h.rows[row as usize].y_min {
        bestover -= h.rows[row as usize].y_min - bottom;
    }
    let mut test_row = row;
    loop {
        if !row_it.at_last(&h.rowl) {
            row_it.forward(&h.rowl);
            test_row = row_it.data();
            let (tmin, tmax) = (
                h.rows[test_row as usize].y_min,
                h.rows[test_row as usize].y_max,
            );
            if tmin <= top && tmax >= bottom {
                let merge_top = tmax.max(h.rows[row as usize].y_max);
                let merge_bottom = tmin.min(h.rows[row as usize].y_min);
                if merge_top - merge_bottom <= rowsize {
                    h.rows[test_row as usize].set_limits(merge_bottom, merge_top);
                    let (tbl, rbl) = (h.rows[test_row as usize].blobs, h.rows[row as usize].blobs);
                    let mut blob_it = EIt::new(&h.bbl, tbl);
                    blob_it.add_list_after(&mut h.bbl, rbl);
                    sort_blobs_x(h, tbl);
                    row_it.backward(&h.rowl);
                    row_it.extract(&mut h.rowl);
                    row_it.forward(&h.rowl);
                    bestover = -1.0;
                }
                let mut overlap = top - bottom;
                let (tmin, tmax) = (
                    h.rows[test_row as usize].y_min,
                    h.rows[test_row as usize].y_max,
                );
                if top > tmax {
                    overlap -= top - tmax;
                }
                if bottom < tmin {
                    overlap -= tmin - bottom;
                }
                if bestover >= rowsize - 1.0 && overlap >= rowsize - 1.0 {
                    result = Overlap::Reject;
                }
                if overlap > bestover {
                    bestover = overlap;
                    row = test_row;
                }
            }
        }
        let t = &h.rows[test_row as usize];
        if !(!row_it.at_last(&h.rowl) && t.y_min <= top && t.y_max >= bottom) {
            break;
        }
    }
    while row_it.data() != row {
        row_it.backward(&h.rowl);
    }
    if (top - bottom - bestover) as f64 > rowsize as f64 * TEXTORD_OVERLAP_X
        && (bestover as f64) < rowsize as f64 * TEXTORD_OVERLAP_X
        && result == Overlap::Assign
    {
        result = Overlap::NewRow;
    }
    (result, row)
}

// ------------------------------------------------------------------ parallel rows
/// `fit_parallel_rows`
pub fn fit_parallel_rows(h: &mut Heap, tb: u32, gradient: f32, _block_edge: i32) {
    let rl = h.to_blocks[tb as usize].rows;
    let mut row_it = EIt::new(&h.rowl, rl);
    row_it.move_to_first(&h.rowl);
    row_it.mark_cycle_pt();
    while !row_it.cycled_list(&h.rowl) {
        let r = row_it.data();
        if h.bbl.empty(h.rows[r as usize].blobs) {
            row_it.extract(&mut h.rowl);
        } else {
            fit_parallel_lms(h, gradient, r);
        }
        row_it.forward(&h.rowl);
    }
    // row_y_order: decreasing by parallel_c
    let pc: Vec<f32> = h.rows.iter().map(|r| r.para_c).collect();
    row_it.sort(&mut h.rowl, |a, b| {
        let (x, y) = (pc[a as usize], pc[b as usize]);
        if x > y {
            -1
        } else if x < y {
            1
        } else {
            0
        }
    });
}

/// `fit_parallel_lms`
pub fn fit_parallel_lms(h: &mut Heap, gradient: f32, row: u32) {
    let mut lms = DetLineFit::default();
    for b in h.bbl.ids(h.rows[row as usize].blobs) {
        if !h.bb[b as usize].joined {
            let bx = h.bb[b as usize].bx;
            lms.add(ICoord::new((bx.l + bx.r) / 2, bx.b));
        }
    }
    let (error, c) = lms.constrained_fit_m(gradient as f64);
    h.row_set_parallel_line(row, gradient, c, error as f32);
    h.rows[row as usize].set_line(gradient, c, error as f32);
}

// ------------------------------------------------------------------ single row (PSM 7 and above)
/// `MakeRowFromBlobs`: a single TO_ROW from the blobs in the list (add_before_then_move to row_it). Returns: mean size.
fn make_row_from_blobs(h: &mut Heap, line_size: f32, blob_list: ListId, row_it: &mut EIt) -> f32 {
    sort_blobs_x(h, blob_list);
    let mut blob_it = EIt::new(&h.bbl, blob_list);
    blob_it.move_to_first(&h.bbl);
    let mut row = NIL;
    let mut total_size = 0f32;
    let mut blob_count = 0;
    while !blob_it.empty(&h.bbl) {
        let blob = blob_it.extract(&mut h.bbl);
        let bx = h.bb[blob as usize].bx;
        let (top, bottom) = (bx.t, bx.b);
        if row == NIL {
            row = h.new_row(blob, top as f32, bottom as f32, line_size);
            row_it.add_before_then_move(&mut h.rowl, row);
        } else {
            h.row_add_blob(row, blob, top as f32, bottom as f32, line_size);
        }
        total_size += (top - bottom) as f32;
        blob_count += 1;
        blob_it.forward(&h.bbl);
    }
    if blob_count > 0 {
        total_size / blob_count as f32
    } else {
        total_size
    }
}

/// `make_single_row`: returns: skew.
pub fn make_single_row(h: &mut Heap, allow_sub_blobs: bool, tb: u32, tbs: &[u32]) -> f32 {
    let (blobs, small, noise, large, rl, block) = {
        let b = &h.to_blocks[tb as usize];
        (
            b.blobs,
            b.small_blobs,
            b.noise_blobs,
            b.large_blobs,
            b.rows,
            b.block,
        )
    };
    let mut blob_it = EIt::new(&h.bbl, blobs);
    let mut row_it = EIt::new(&h.rowl, rl);
    blob_it.add_list_after(&mut h.bbl, small);
    blob_it.add_list_after(&mut h.bbl, noise);
    blob_it.add_list_after(&mut h.bbl, large);
    if h.bbl.singleton(blobs) && allow_sub_blobs {
        blob_it.move_to_first(&h.bbl);
        let cb = h.bb[blob_it.data() as usize].cblob;
        let size = make_row_from_sub_blobs(h, tb, cb, &mut row_it);
        if size > h.to_blocks[tb as usize].line_size {
            h.to_blocks[tb as usize].line_size = size;
        }
    } else if h.bbl.empty(blobs) {
        let bx = h.ocr.blocks[block as usize].bx;
        let fb = h.ols.fake_blob(bx);
        let cb = h.add_cblob(fb);
        let nb = h.new_bbox(cb);
        blob_it.add_after_then_move(&mut h.bbl, nb);
    }
    let ls = h.to_blocks[tb as usize].line_size;
    make_row_from_blobs(h, ls, blobs, &mut row_it);
    for r in h.rowl.ids(rl) {
        fit_lms_line(h, r);
    }
    compute_page_skew(h, tbs).0
}

/// `MakeRowFromSubBlobs`
fn make_row_from_sub_blobs(h: &mut Heap, tb: u32, cblob: u32, row_it: &mut EIt) -> f32 {
    if cblob == NIL {
        return 0.0;
    }
    let small = h.to_blocks[tb as usize].small_blobs;
    let mut bb_it = EIt::new(&h.bbl, small);
    let first_ol = h.ols.links.first(h.cblobs[cblob as usize].outlines);
    let children = h.ols.get(first_ol).children;
    if h.ols.links.empty(children) {
        return 0.0;
    }
    for c in h.ols.links.ids(children) {
        let cc = h.ols.deep_copy(c);
        let nb = h.ols.blob_from_outline(cc);
        h.ols.check_inverse_flag_and_direction(nb.outlines);
        let cid = h.add_cblob(nb);
        let b = h.new_bbox(cid);
        bb_it.add_after_then_move(&mut h.bbl, b);
    }
    let ls = h.to_blocks[tb as usize].line_size;
    make_row_from_blobs(h, ls, small, row_it)
}

// ------------------------------------------------------------------ x-height
pub fn get_min_max_xheight(block_linesize: i32) -> (i32, i32) {
    let mut min = (block_linesize as f64 * TEXTORD_MINXH).floor() as i32;
    if min < TEXTORD_MIN_XHEIGHT {
        min = TEXTORD_MIN_XHEIGHT;
    }
    (min, (block_linesize as f64 * 3.0).ceil() as i32)
}

pub fn get_row_category(h: &Heap, row: u32) -> RowCategory {
    let r = &h.rows[row as usize];
    if r.xheight <= 0.0 {
        RowCategory::Invalid
    } else if r.ascrise > 0.0 {
        RowCategory::AscendersFound
    } else if r.descdrop != 0.0 {
        RowCategory::DescendersFound
    } else {
        RowCategory::Unknown
    }
}

fn within_error_margin(test: f32, num: f32, margin: f32) -> bool {
    test >= num * (1.0 - margin) && test <= num * (1.0 + margin)
}

/// `textord_single_height_mode && block->block->classify_rotation().y() == 0.0`
fn single_height_mode(h: &Heap, tb: u32) -> bool {
    h.lp.textord_single_height_mode
        && h.ocr.blocks[h.to_blocks[tb as usize].block as usize]
            .classify_rotation
            .y
            == 0.0
}

/// `Textord::compute_block_xheight`
pub fn compute_block_xheight(h: &mut Heap, tb: u32, gradient: f32) {
    let asc_frac_xheight = (K_ASCENDER_FRACTION / K_XHEIGHT_FRACTION) as f32;
    let desc_frac_xheight = (K_DESCENDER_FRACTION / K_XHEIGHT_FRACTION) as f32;
    let rl = h.to_blocks[tb as usize].rows;
    if h.rowl.empty(rl) {
        return;
    }
    let ls = h.to_blocks[tb as usize].line_size;
    let (min_height, max_height) = get_min_max_xheight(ls as i32);
    let mut row_asc_xheights = Stats::new(min_height, max_height);
    let mut row_asc_ascrise = Stats::new(
        (min_height as f32 * asc_frac_xheight) as i32,
        (max_height as f32 * asc_frac_xheight) as i32,
    );
    let min_desc_height = (min_height as f32 * desc_frac_xheight) as i32;
    let max_desc_height = (max_height as f32 * desc_frac_xheight) as i32;
    let mut row_asc_descdrop = Stats::new(min_desc_height, max_desc_height);
    let mut row_desc_xheights = Stats::new(min_height, max_height);
    let mut row_desc_descdrop = Stats::new(min_desc_height, max_desc_height);
    let mut row_cap_xheights = Stats::new(min_height, max_height);
    let mut row_cap_floating_xheights = Stats::new(min_height, max_height);
    for row in h.rowl.ids(rl) {
        if h.rows[row as usize].xheight <= 0.0 {
            compute_row_xheight(h, tb, row, gradient, ls as i32);
        }
        let r = &h.rows[row as usize];
        match get_row_category(h, row) {
            RowCategory::AscendersFound => {
                row_asc_xheights.add(r.xheight as i32, r.xheight_evidence);
                row_asc_ascrise.add(r.ascrise as i32, r.xheight_evidence);
                row_asc_descdrop.add((-r.descdrop) as i32, r.xheight_evidence);
            }
            RowCategory::DescendersFound => {
                row_desc_xheights.add(r.xheight as i32, r.xheight_evidence);
                row_desc_descdrop.add((-r.descdrop) as i32, r.xheight_evidence);
            }
            RowCategory::Unknown => fill_heights(
                h,
                row,
                gradient,
                min_height,
                max_height,
                &mut row_cap_xheights,
                &mut row_cap_floating_xheights,
            ),
            RowCategory::Invalid => {}
        }
    }
    let (mut xheight, mut ascrise, mut descdrop) = (0f32, 0f32, 0f32);
    if row_asc_xheights.get_total() > 0 {
        xheight = row_asc_xheights.median() as f32;
        ascrise = row_asc_ascrise.median() as f32;
        descdrop = -row_asc_descdrop.median() as f32;
    } else if row_desc_xheights.get_total() > 0 {
        xheight = row_desc_xheights.median() as f32;
        descdrop = -row_desc_descdrop.median() as f32;
    } else if row_cap_xheights.get_total() > 0 {
        compute_xheight_from_modes(
            &mut row_cap_xheights,
            &row_cap_floating_xheights,
            single_height_mode(h, tb),
            min_height,
            max_height,
            &mut xheight,
            &mut ascrise,
        );
        if ascrise == 0.0 {
            xheight = (row_cap_xheights.median() * K_XHEIGHT_CAP_RATIO) as f32;
        }
    } else {
        xheight = (ls as f64 * K_XHEIGHT_FRACTION) as f32;
    }
    let mut corrected = false;
    if xheight < TEXTORD_MIN_XHEIGHT as f32 {
        xheight = TEXTORD_MIN_XHEIGHT as f32;
        corrected = true;
    }
    if corrected || ascrise <= 0.0 {
        ascrise = xheight * asc_frac_xheight;
    }
    if corrected || descdrop >= 0.0 {
        descdrop = -(xheight * desc_frac_xheight);
    }
    h.to_blocks[tb as usize].xheight = xheight;
    for row in h.rowl.ids(rl) {
        correct_row_xheight(h, row, xheight, ascrise, descdrop);
    }
}

/// `Textord::compute_row_xheight`
/// `tb`: the line's TO_BLOCK (`textord_single_height_mode && classify_rotation().y() == 0.0`).
pub fn compute_row_xheight(h: &mut Heap, tb: u32, row: u32, gradient: f32, block_line_size: i32) {
    if !h.rows[row as usize].rep_chars_marked() {
        mark_repeated_chars(h, row);
    }
    let (min_height, max_height) = get_min_max_xheight(block_line_size);
    let mut heights = Stats::new(min_height, max_height);
    let mut floating_heights = Stats::new(min_height, max_height);
    fill_heights(
        h,
        row,
        gradient,
        min_height,
        max_height,
        &mut heights,
        &mut floating_heights,
    );
    let (mut xh, mut asc) = (0f32, 0f32);
    let ev = compute_xheight_from_modes(
        &mut heights,
        &floating_heights,
        single_height_mode(h, tb),
        min_height,
        max_height,
        &mut xh,
        &mut asc,
    );
    let r = &mut h.rows[row as usize];
    r.ascrise = asc;
    r.xheight = xh;
    r.xheight_evidence = ev;
    r.descdrop = 0.0;
    if r.xheight > 0.0 {
        let d = compute_row_descdrop(h, row, gradient, ev, &heights);
        h.rows[row as usize].descdrop = d as f32;
    }
}

/// `fill_heights`
pub fn fill_heights(
    h: &Heap,
    row: u32,
    gradient: f32,
    min_height: i32,
    max_height: i32,
    heights: &mut Stats,
    floating: &mut Stats,
) {
    let _ = gradient;
    let r = &h.rows[row as usize];
    let mut it = EIt::new(&h.bbl, r.blobs);
    if it.empty(&h.bbl) {
        return;
    }
    let has_rep_chars = r.rep_chars_marked() && r.num_repeated_sets > 0;
    loop {
        let blob = it.data();
        let b = &h.bb[blob as usize];
        if !b.joined {
            let xcentre = (b.bx.l + b.bx.r) as f32 / 2.0;
            let mut top = b.bx.t as f32;
            let height = b.bx.height() as f32;
            // textord_fix_xheight_bug
            top = (top as f64 - r.baseline.y(xcentre as f64)) as f32;
            if top >= min_height as f32 && top <= max_height as f32 {
                heights.add((top as f64 + 0.5).floor() as i32, 1);
                if ((height / top) as f64) < TEXTORD_MIN_BLOB_HEIGHT_FRACTION {
                    floating.add((top as f64 + 0.5).floor() as i32, 1);
                }
            }
        }
        if has_rep_chars && b.repeated_set != 0 {
            let rs = b.repeated_set;
            it.forward(&h.bbl);
            while !it.at_first(&h.bbl) && h.bb[it.data() as usize].repeated_set == rs {
                it.forward(&h.bbl);
            }
        } else {
            it.forward(&h.bbl);
        }
        if it.at_first(&h.bbl) {
            break;
        }
    }
}

/// `compute_xheight_from_modes`
pub fn compute_xheight_from_modes(
    heights: &mut Stats,
    floating: &Stats,
    cap_only: bool,
    min_height: i32,
    max_height: i32,
    xheight: &mut f32,
    ascrise: &mut f32,
) -> i32 {
    let mut blob_index = heights.mode();
    let blob_count = heights.pile_count(blob_index);
    if blob_count == 0 {
        return 0;
    }
    let modes = compute_height_modes(heights, min_height, max_height, MAX_HEIGHT_MODES);
    let mut mode_count = modes.len();
    if cap_only && mode_count > 1 {
        mode_count = 1;
    }
    let mut in_best_pile = false;
    let mut prev_size = -i32::MAX;
    let mut best_count = 0;
    for x in 0..mode_count.saturating_sub(1) {
        if modes[x] != prev_size.wrapping_add(1) {
            in_best_pile = false;
        }
        let mxc = heights.pile_count(modes[x]) - floating.pile_count(modes[x]);
        if mxc as f64 >= blob_count as f64 * TEXTORD_XHEIGHT_MODE_FRACTION
            && (in_best_pile || mxc > best_count)
        {
            for asc in x + 1..mode_count {
                let ratio = modes[asc] as f32 / modes[x] as f32;
                if TEXTORD_ASCX_RATIO_MIN < ratio as f64
                    && (ratio as f64) < TEXTORD_ASCX_RATIO_MAX
                    && heights.pile_count(modes[asc]) as f64
                        >= blob_count as f64 * TEXTORD_ASCHEIGHT_MODE_FRACTION
                {
                    if mxc > best_count {
                        in_best_pile = true;
                        best_count = mxc;
                    }
                    prev_size = modes[x];
                    *xheight = modes[x] as f32;
                    *ascrise = (modes[asc] - modes[x]) as f32;
                }
            }
        }
    }
    if *xheight == 0.0 {
        if floating.get_total() > 0 {
            for x in min_height..max_height {
                heights.add(x, -floating.pile_count(x));
            }
            blob_index = heights.mode();
            for x in min_height..max_height {
                heights.add(x, floating.pile_count(x));
            }
        }
        *xheight = blob_index as f32;
        *ascrise = 0.0;
        best_count = heights.pile_count(blob_index);
    }
    best_count
}

/// `compute_row_descdrop`
fn compute_row_descdrop(
    h: &Heap,
    row: u32,
    gradient: f32,
    xheight_blob_count: i32,
    asc_heights: &Stats,
) -> i32 {
    let r = &h.rows[row as usize];
    let mut i_min = asc_heights.min_bucket();
    if ((i_min as f32 / r.xheight) as f64) < TEXTORD_ASCX_RATIO_MIN {
        i_min = (r.xheight as f64 * TEXTORD_ASCX_RATIO_MIN + 0.5).floor() as i32;
    }
    let mut i_max = asc_heights.max_bucket();
    if ((i_max as f32 / r.xheight) as f64) > TEXTORD_ASCX_RATIO_MAX {
        i_max = (r.xheight as f64 * TEXTORD_ASCX_RATIO_MAX).floor() as i32;
    }
    let mut num_potential_asc = 0;
    for i in i_min..=i_max {
        num_potential_asc += asc_heights.pile_count(i);
    }
    let min_height = (r.xheight as f64 * TEXTORD_DESCX_RATIO_MIN + 0.5).floor() as i32;
    let max_height = (r.xheight as f64 * TEXTORD_DESCX_RATIO_MAX).floor() as i32;
    let mut heights = Stats::new(min_height, max_height);
    for b in h.bbl.ids(r.blobs) {
        let bb = &h.bb[b as usize];
        if !bb.joined {
            let xcentre = (bb.bx.l + bb.bx.r) as f32 / 2.0;
            let height = gradient * xcentre + r.para_c - bb.bx.b as f32;
            if height >= min_height as f32 && height <= max_height as f32 {
                heights.add((height as f64 + 0.5).floor() as i32, 1);
            }
        }
    }
    let blob_index = heights.mode();
    let mut blob_count = heights.pile_count(blob_index);
    let total_fraction =
        (TEXTORD_DESCHEIGHT_MODE_FRACTION + TEXTORD_ASCHEIGHT_MODE_FRACTION) as f32;
    if ((blob_count + num_potential_asc) as f32) < xheight_blob_count as f32 * total_fraction {
        blob_count = 0;
    }
    if blob_count > 0 { -blob_index } else { 0 }
}

/// `compute_height_modes`
fn compute_height_modes(
    heights: &Stats,
    min_height: i32,
    max_height: i32,
    maxmodes: usize,
) -> Vec<i32> {
    let mut modes: Vec<i32> = Vec::new();
    let (mut least_count, mut least_index) = (i32::MAX, usize::MAX);
    for h in min_height..=max_height {
        let pc = heights.pile_count(h);
        if pc <= 0 {
            continue;
        }
        if modes.len() < maxmodes {
            if pc < least_count {
                least_count = pc;
                least_index = modes.len();
            }
            modes.push(h);
        } else if pc >= least_count {
            while least_index < maxmodes - 1 {
                modes[least_index] = modes[least_index + 1];
                least_index += 1;
            }
            modes[maxmodes - 1] = h;
            if pc == least_count {
                least_index = maxmodes - 1;
            } else {
                least_count = heights.pile_count(modes[0]);
                least_index = 0;
                for (d, &m) in modes.iter().enumerate().skip(1) {
                    let p = heights.pile_count(m);
                    if p < least_count {
                        least_count = p;
                        least_index = d;
                    }
                }
            }
        }
    }
    modes
}

/// `correct_row_xheight`
pub fn correct_row_xheight(h: &mut Heap, row: u32, xheight: f32, ascrise: f32, descdrop: f32) {
    let cat = get_row_category(h, row);
    let r = &mut h.rows[row as usize];
    let margin = TEXTORD_XHEIGHT_ERROR_MARGIN as f32;
    let normal_xheight = within_error_margin(r.xheight, xheight, margin);
    let cap_xheight = within_error_margin(r.xheight, xheight + ascrise, margin);
    if cat == RowCategory::AscendersFound {
        if r.descdrop >= 0.0 {
            r.descdrop = r.xheight * (descdrop / xheight);
        }
    } else if cat == RowCategory::Invalid
        || (cat == RowCategory::DescendersFound && (normal_xheight || cap_xheight))
        || (cat == RowCategory::Unknown && normal_xheight)
    {
        r.xheight = xheight;
        r.ascrise = ascrise;
        r.descdrop = descdrop;
    } else if cat == RowCategory::DescendersFound {
        r.ascrise = r.xheight * (ascrise / xheight);
    } else if cat == RowCategory::Unknown {
        r.all_caps = true;
        if cap_xheight {
            r.xheight = xheight;
            r.ascrise = ascrise;
            r.descdrop = descdrop;
        } else {
            r.ascrise = r.xheight * (ascrise / (xheight + ascrise));
            r.xheight -= r.ascrise;
            r.descdrop = r.xheight * (descdrop / xheight);
        }
    }
}

/// `mark_repeated_chars`
pub fn mark_repeated_chars(h: &mut Heap, row: u32) {
    let bl = h.rows[row as usize].blobs;
    let mut box_it = EIt::new(&h.bbl, bl);
    let mut num_repeated_sets = 0;
    if !box_it.empty(&h.bbl) {
        loop {
            let mut bblob = box_it.data();
            let mut repeat_length = 1;
            let b = &h.bb[bblob as usize];
            if b.flow == FlowType::Leader && !b.joined && b.cblob != NIL {
                let mut test_it = box_it;
                test_it.forward(&h.bbl);
                while !test_it.at_first(&h.bbl) {
                    bblob = test_it.data();
                    if h.bb[bblob as usize].flow != FlowType::Leader {
                        break;
                    }
                    test_it.forward(&h.bbl);
                    bblob = test_it.data();
                    if h.bb[bblob as usize].joined || h.bb[bblob as usize].cblob == NIL {
                        repeat_length = 0;
                        break;
                    }
                    repeat_length += 1;
                }
            }
            if repeat_length >= K_MIN_LEADER_COUNT {
                num_repeated_sets += 1;
                while repeat_length > 0 {
                    let d = box_it.data();
                    h.bb[d as usize].repeated_set = num_repeated_sets;
                    box_it.forward(&h.bbl);
                    repeat_length -= 1;
                }
            } else {
                h.bb[bblob as usize].repeated_set = 0;
                box_it.forward(&h.bbl);
            }
            if box_it.at_first(&h.bbl) {
                break;
            }
        }
    }
    h.rows[row as usize].num_repeated_sets = num_repeated_sets;
}

// ------------------------------------------------------------------ underlines / pre-joining
/// `test_underline` (blkocc.cpp): by line pixel projection.
pub fn test_underline(h: &Heap, cb: &super::outline::CBlob, baseline: i32, xheight: i32) -> bool {
    let bx = h.ols.blob_box(cb);
    let blob_width = bx.width();
    let mut projection = Stats::new(bx.b, bx.t);
    for o in h.ols.links.ids(cb.outlines) {
        horizontal_coutline_projection(h, o, &mut projection);
    }
    let mut desc_occ = 0;
    let mut occ = bx.b;
    while occ < baseline {
        if occ <= bx.t && projection.pile_count(occ) > desc_occ {
            desc_occ = projection.pile_count(occ);
        }
        occ += 1;
    }
    let mut x_occ = 0;
    occ = baseline;
    while occ <= baseline + xheight {
        if occ >= bx.b && occ <= bx.t && projection.pile_count(occ) > x_occ {
            x_occ = projection.pile_count(occ);
        }
        occ += 1;
    }
    let mut asc_occ = 0;
    occ = baseline + xheight + 1;
    while occ <= bx.t {
        if occ >= bx.b && projection.pile_count(occ) > asc_occ {
            asc_occ = projection.pile_count(occ);
        }
        occ += 1;
    }
    if desc_occ == 0 && x_occ == 0 && asc_occ == 0 {
        // tprintf("Bottom=...") + projection.print(); a default-constructed STATS gets no buckets from
        // set_range when top - bottom == 0 (or top < bottom), and print() then writes nothing.
        let mut m = format!(
            "Bottom={}, top={}, base={baseline}, x={xheight}",
            bx.b, bx.t
        );
        if bx.t > bx.b {
            m.push('\n');
            m.push_str(&projection.print_text());
        }
        h.lp.tprintf(m);
    }
    if desc_occ > x_occ + x_occ && desc_occ as f64 > blob_width as f64 * TEXTORD_UNDERLINE_THRESHOLD
    {
        return true;
    }
    asc_occ > x_occ + x_occ && asc_occ as f64 > blob_width as f64 * TEXTORD_UNDERLINE_THRESHOLD
}

fn horizontal_coutline_projection(h: &Heap, o: u32, stats: &mut Stats) {
    let ol = h.ols.get(o);
    let mut pos = ol.start;
    for &s in &ol.steps {
        let st = super::outline::STEP_COORDS[s as usize];
        if st.y > 0 {
            stats.add(pos.y, pos.x);
        } else if st.y < 0 {
            stats.add(pos.y - 1, -pos.x);
        }
        pos += st;
    }
    for c in h.ols.links.ids(ol.children) {
        horizontal_coutline_projection(h, c, stats);
    }
}

fn count_overlaps(h: &Heap, bx: &TBox, min_height: i32, blobs: ListId) -> i32 {
    h.bbl
        .ids(blobs)
        .into_iter()
        .filter(|&b| {
            let bb = h.bb[b as usize].bx;
            bb.height() >= min_height && bx.major_overlap(&bb)
        })
        .count() as i32
}

/// `separate_underlines`
pub fn separate_underlines(h: &mut Heap, tb: u32, gradient: f32, rotation: FCoord) {
    let (under, large, rl, ls) = {
        let b = &h.to_blocks[tb as usize];
        (b.underlines, b.large_blobs, b.rows, b.line_size)
    };
    let mut under_it = EIt::new(&h.bbl, under);
    let mut large_it = EIt::new(&h.bbl, large);
    let min_blob_height = (TEXTORD_MIN_BLOB_HEIGHT_FRACTION * ls as f64 + 0.5) as i32;
    let length = (1.0 + gradient * gradient).sqrt();
    let g_vec = FCoord::new(1.0 / length, -gradient / length);
    let mut blob_rotation = FCoord::new(rotation.x, -rotation.y);
    blob_rotation.rotate(g_vec);
    for row in h.rowl.ids(rl) {
        let bl = h.rows[row as usize].blobs;
        let mut blob_it = EIt::new(&h.bbl, bl);
        blob_it.mark_cycle_pt();
        while !blob_it.cycled_list(&h.bbl) {
            let blob = blob_it.data();
            let bx = h.bb[blob as usize].bx;
            if bx.width() as f64 > ls as f64 * TEXTORD_UNDERLINE_WIDTH {
                let cb = h.bb[blob as usize].cblob;
                let rotated =
                    super::outline::rotate_cblob(&mut h.ols, &h.cblobs[cb as usize], blob_rotation);
                let icp = h.rows[row as usize].y_origin as i16 as i32;
                let xh = (ls as f64 * (K_XHEIGHT_FRACTION + K_ASCENDER_FRACTION / 2.0)) as f32
                    as i16 as i32;
                if test_underline(h, &rotated, icp, xh) {
                    let e = blob_it.extract(&mut h.bbl);
                    under_it.add_after_then_move(&mut h.bbl, e);
                } else if count_overlaps(h, &bx, min_blob_height, bl) > TEXTORD_MAX_BLOB_OVERLAPS {
                    let e = blob_it.extract(&mut h.bbl);
                    large_it.add_after_then_move(&mut h.bbl, e);
                }
            }
            blob_it.forward(&h.bbl);
        }
    }
}

/// `pre_associate_blobs`
pub fn pre_associate_blobs(h: &mut Heap, tb: u32) {
    let rl = h.to_blocks[tb as usize].rows;
    let chop_xh = (h.to_blocks[tb as usize].line_size as f64
        * K_XHEIGHT_FRACTION
        * TEXTORD_CHOP_WIDTH) as f32;
    for row in h.rowl.ids(rl) {
        let bl = h.rows[row as usize].blobs;
        let mut blob_it = EIt::new(&h.bbl, bl);
        blob_it.mark_cycle_pt();
        while !blob_it.cycled_list(&h.bbl) {
            let blob = blob_it.data();
            let mut blob_box = h.bb[blob as usize].bx;
            let start_it = blob_it;
            loop {
                let mut overlap = false;
                if !blob_it.at_last(&h.bbl) {
                    let next = blob_it.data_relative(&h.bbl, 1);
                    overlap = blob_box.major_x_overlap(&h.bb[next as usize].bx);
                    if overlap {
                        h.merge(blob, next);
                        blob_box = h.bb[blob as usize].bx;
                        blob_it.forward(&h.bbl);
                    }
                }
                if !overlap {
                    break;
                }
            }
            h.chop(blob, &start_it, &mut blob_it, chop_xh);
            blob_it.forward(&h.bbl);
        }
    }
}

// ------------------------------------------------------------------ spline rows
/// `Textord::make_spline_rows`
pub fn make_spline_rows(h: &mut Heap, tb: u32, gradient: f32) {
    let rl = h.to_blocks[tb as usize].rows;
    let mut row_it = EIt::new(&h.rowl, rl);
    row_it.move_to_first(&h.rowl);
    row_it.mark_cycle_pt();
    while !row_it.cycled_list(&h.rowl) {
        let r = row_it.data();
        if h.bbl.empty(h.rows[r as usize].blobs) {
            row_it.extract(&mut h.rowl);
        } else {
            make_baseline_spline(h, r, tb);
        }
        row_it.forward(&h.rowl);
    }
    // textord_old_baselines
    super::oldbasel::make_old_baselines(h, tb, gradient);
}

/// `make_baseline_spline` (textord_parallel_baselines: always straight)
fn make_baseline_spline(h: &mut Heap, row: u32, tb: u32) {
    let (x0, xn) = segment_baseline(h, row, tb);
    let r = &mut h.rows[row as usize];
    r.baseline = QSpline::from_coeffs(&[x0, xn], &[(0.0, r.m as f64, r.c as f64)]);
}

/// `segment_baseline`: returns only the first and last xstarts (needed for parallel baselines).
fn segment_baseline(h: &Heap, row: u32, tb: u32) -> (i32, i32) {
    let r = &h.rows[row as usize];
    let bl = r.blobs;
    let mut blob_it = EIt::new(&h.bbl, bl);
    let mut new_it = blob_it;
    let mut bx = h.box_next_pre_chopped(&mut blob_it);
    let x0 = bx.l;
    let mut segments = 1;
    let mut blobcount = h.bbl.length(bl);
    if blobcount <= TEXTORD_SPLINE_MEDIANWIN || blobcount < TEXTORD_SPLINE_MINBLOBS {
        blob_it.move_to_last(&h.bbl);
        return (x0, h.bb[blob_it.data() as usize].bx.r);
    }
    let line_size = h.to_blocks[tb as usize].line_size;
    let mut yshifts: Vec<(f32, i32)> = Vec::new();
    let sorted_add = |v: &mut Vec<(f32, i32)>, value: f32, key: i32| {
        // SORTED_FLOATS::add: inserted before equal elements. `!(a < b)` is kept as written: it is
        // not `a >= b` when one side is NaN.
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        let pos = v.iter().position(|e| !(e.0 < value)).unwrap_or(v.len());
        v.insert(pos, (value, key));
    };
    let mut last_state = 0;
    new_it.mark_cycle_pt();
    let mut blobindex = 0;
    let mut new_box = TBox::NULL;
    while blobindex < TEXTORD_SPLINE_MEDIANWIN {
        new_box = h.box_next_pre_chopped(&mut new_it);
        let middle = ((new_box.l + new_box.r) as f64 / 2.0) as f32;
        let yshift = new_box.b as f32 - r.m * middle - r.c;
        sorted_add(&mut yshifts, yshift, blobindex);
        if new_it.cycled_list(&h.bbl) {
            return (x0, new_box.r);
        }
        blobindex += 1;
    }
    blobcount = 0;
    while blobcount < TEXTORD_SPLINE_MEDIANWIN / 2 {
        bx = h.box_next_pre_chopped(&mut blob_it);
        blobcount += 1;
    }
    loop {
        new_box = h.box_next_pre_chopped(&mut new_it);
        let yshift = yshifts[(TEXTORD_SPLINE_MEDIANWIN / 2) as usize].0;
        let state = if yshift as f64 > TEXTORD_SPLINE_SHIFT_FRACTION * line_size as f64 {
            1
        } else if -yshift as f64 > TEXTORD_SPLINE_SHIFT_FRACTION * line_size as f64 {
            -1
        } else {
            0
        };
        if state != last_state && blobcount > TEXTORD_SPLINE_MINBLOBS {
            segments += 1;
            blobcount = 0;
        }
        last_state = state;
        let rk = blobindex - TEXTORD_SPLINE_MEDIANWIN;
        if let Some(p) = yshifts.iter().position(|e| e.1 == rk) {
            yshifts.remove(p);
        }
        bx = h.box_next_pre_chopped(&mut blob_it);
        let middle = ((new_box.l + new_box.r) as f64 / 2.0) as f32;
        let yshift = new_box.b as f32 - r.m * middle - r.c;
        sorted_add(&mut yshifts, yshift, blobindex);
        blobindex += 1;
        blobcount += 1;
        if new_it.cycled_list(&h.bbl) {
            break;
        }
    }
    let _ = (bx, segments);
    (x0, new_box.r)
}
