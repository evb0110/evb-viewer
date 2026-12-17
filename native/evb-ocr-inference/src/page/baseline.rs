// Modified by EVB Viewer: removed upstream diagnostics.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/baselinedetect.cpp
//   Copyright 2012 Google Inc. All Rights Reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! baselinedetect.cpp port: BaselineRow / BaselineBlock / BaselineDetect (`ComputeStraightBaselines`,
//! `ComputeBaselineSplinesAndXheights`).
#![allow(dead_code)]

use super::blobbox::Heap;
use super::geom::{DetLineFit, FCoord, ICoord, Llsq, QSpline, Stats, TBox, int_cast_rounded};
use super::makerow::{
    compute_block_xheight, compute_row_xheight, make_spline_rows, pre_associate_blobs,
    separate_underlines,
};
use std::f64::consts::PI;

const K_MAX_DISPLACEMENTS_MODES: usize = 3;
const K_NUM_SKIP_POINTS: usize = 3;
const K_MAX_SKEW_DEVIATION: f64 = 1.0 / 64.0;
const K_OFFSET_QUANTIZATION_FACTOR: f64 = 3.0 / 64.0;
const K_FIT_HALFRANGE_FACTOR: f64 = 6.0 / 64.0;
const K_MAX_BASELINE_ERROR: f64 = 3.0 / 64.0;
const K_MAX_BLOB_SIZE_MULTIPLE: f64 = 1.3;
const K_MIN_FITTING_LINESPACINGS: f64 = 0.25;

/// `MedianOfCircularValues` (plain median due to the copy-paste bug in Tesseract; via nth_element)
fn median_of_circular_values<T: Copy + PartialOrd>(v: &mut [T]) -> T {
    let mi = v.len() / 2;
    super::sort::nth_element(v, mi, |a, b| a < b);
    v[mi]
}

#[derive(Clone)]
struct BaselineRow {
    row: u32,
    bounding_box: TBox,
    pt1: FCoord,
    pt2: FCoord,
    error: f64,
    good: bool,
    disp_quant_factor: f64,
    fit_halfrange: f64,
    max_baseline_error: f64,
    fitter: DetLineFit,
    displacement_modes: Vec<f64>,
}

impl BaselineRow {
    fn new(h: &Heap, line_spacing: f64, row: u32) -> BaselineRow {
        let mut bx = TBox::NULL;
        for b in h.bbl.ids(h.rows[row as usize].blobs) {
            bx.add(&h.bb[b as usize].bx);
        }
        BaselineRow {
            row,
            bounding_box: bx,
            pt1: FCoord::default(),
            pt2: FCoord::default(),
            error: 0.0,
            good: false,
            disp_quant_factor: K_OFFSET_QUANTIZATION_FACTOR * line_spacing,
            fit_halfrange: K_FIT_HALFRANGE_FACTOR * line_spacing,
            max_baseline_error: K_MAX_BASELINE_ERROR * line_spacing,
            fitter: DetLineFit::default(),
            displacement_modes: Vec::new(),
        }
    }
    fn angle(&self) -> f64 {
        let d = self.pt2 - self.pt1;
        let a = d.angle() as f64;
        (a + PI * 1.5) % PI - PI * 0.5
    }
    fn straight_y_at_x(&self, x: f64) -> f64 {
        let den = (self.pt2.x - self.pt1.x) as f64;
        if den == 0.0 {
            return (self.pt1.y + self.pt2.y) as f64 / 2.0;
        }
        self.pt1.y as f64 + (x - self.pt1.x as f64) * (self.pt2.y - self.pt1.y) as f64 / den
    }
    /// `SetupOldLineParameters`
    fn setup_old_line_parameters(&self, h: &mut Heap) {
        let gradient = self.angle().tan();
        let para_c = self.straight_y_at_x(0.0) as f32;
        h.rows[self.row as usize].set_line(gradient as f32, para_c, self.error as f32);
        h.row_set_parallel_line(self.row, gradient as f32, para_c, self.error as f32);
    }
    fn space_between(&self, o: &BaselineRow) -> f64 {
        let x = ((self.bounding_box.l.max(o.bounding_box.l)
            + self.bounding_box.r.min(o.bounding_box.r)) as f32)
            / 2.0;
        let y = ((self.straight_y_at_x(x as f64) + o.straight_y_at_x(x as f64)) / 2.0) as f32;
        let pt = FCoord::new(x, y);
        (self.perp_distance_from_baseline(pt) + o.perp_distance_from_baseline(pt)) as f64
    }
    fn perp_disp(&self, direction: FCoord) -> f64 {
        let middle_x = (self.bounding_box.l + self.bounding_box.r) as f32 / 2.0;
        let middle_pos = FCoord::new(middle_x, self.straight_y_at_x(middle_x as f64) as f32);
        (direction.cross(middle_pos) / direction.length()) as f64
    }
    fn perp_distance_from_baseline(&self, pt: FCoord) -> f32 {
        let bv = self.pt2 - self.pt1;
        let ov = pt - self.pt1;
        let distance = bv.cross(ov);
        let sqlength = bv.sqlength();
        if sqlength == 0.0 {
            return 0.0;
        }
        (distance * distance / sqlength).sqrt()
    }
    /// `FitBaseline`
    fn fit_baseline(&mut self, h: &mut Heap, use_box_bottoms: bool) -> bool {
        if !use_box_bottoms {
            for b in h.bbl.ids(h.rows[self.row as usize].blobs) {
                h.estimate_baseline_position(b);
            }
        }
        self.fit_baseline_estimated(h)
    }

    /// `FitBaseline` after the blobs' baseline positions are estimated (only reads the heap).
    fn fit_baseline_estimated(&mut self, h: &Heap) -> bool {
        self.fitter.clear();
        let mut llsq = Llsq::default();
        for b in h.bbl.ids(h.rows[self.row as usize].blobs) {
            let bx = h.bb[b as usize].bx;
            let x_middle = (bx.l + bx.r) / 2;
            let bp = h.bb[b as usize].baseline_y;
            self.fitter
                .add_hw(ICoord::new(x_middle, bp), bx.width() / 2);
            llsq.add(x_middle as f64, bp as f64);
        }
        let (err, p1, p2) = self.fitter.fit();
        self.error = err;
        self.pt1 = FCoord::from_i(p1);
        self.pt2 = FCoord::from_i(p2);
        let (mut pt1, mut pt2) = (p1, p2);
        if self.error > self.max_baseline_error && self.fitter.sufficient_points() {
            let (e2, q1, q2) = self.fitter.fit_skip(K_NUM_SKIP_POINTS, K_NUM_SKIP_POINTS);
            pt1 = q1;
            pt2 = q2;
            if e2 < self.error / 2.0 {
                self.error = e2;
                self.pt1 = FCoord::from_i(q1);
                self.pt2 = FCoord::from_i(q2);
            }
        }
        let direction = FCoord::from_i(pt2 - pt1);
        let target_offset = direction.cross(FCoord::from_i(pt1)) as f64;
        self.good = false;
        self.fit_constrained_if_better(direction, 0.0, target_offset);
        if self.angle().abs() > PI * 0.25 {
            self.pt1 = llsq.mean_point();
            self.pt2 = self.pt1 + FCoord::new(1.0, llsq.m() as f32);
            let m = llsq.m();
            let c = llsq.c(m);
            self.error = llsq.rms(m, c);
            self.good = false;
        }
        self.good
    }
    fn adjust_to_parallel(&mut self, h: &Heap, direction: FCoord) {
        self.setup_blob_displacements(h, direction);
        if self.displacement_modes.is_empty() {
            return;
        }
        let t = self.displacement_modes[0];
        self.fit_constrained_if_better(direction, 0.0, t);
    }
    fn adjust_to_grid(
        &mut self,
        h: &Heap,
        direction: FCoord,
        line_spacing: f64,
        line_offset: f64,
    ) -> f64 {
        if h.bbl.empty(h.rows[self.row as usize].blobs) {
            return line_offset;
        }
        let mut best_error = 0.0;
        let mut best_index: i32 = -1;
        for (i, &blob_y) in self.displacement_modes.iter().enumerate() {
            let error = spacing_model_error(blob_y, line_spacing, line_offset);
            if best_index < 0 || error < best_error {
                best_error = error;
                best_index = i as i32;
            }
        }
        let model_margin = self.max_baseline_error - best_error;
        if best_index >= 0 && model_margin > 0.0 {
            let perp_disp = self.perp_disp(direction);
            let shift = self.displacement_modes[best_index as usize] - perp_disp;
            if shift.abs() > self.max_baseline_error {
                let t = self.displacement_modes[best_index as usize];
                self.fit_constrained_if_better(direction, model_margin, t);
            }
        }
        self.perp_disp(direction) % line_spacing
    }
    fn setup_blob_displacements(&mut self, h: &Heap, direction: FCoord) {
        self.displacement_modes.clear();
        let mut dists = Vec::new();
        let (mut mn, mut mx) = (f32::MAX as f64, -(f32::MAX as f64));
        for b in h.bbl.ids(h.rows[self.row as usize].blobs) {
            let bx = h.bb[b as usize].bx;
            let pos = FCoord::new(
                (bx.l + bx.r) as f32 / 2.0,
                h.bb[b as usize].baseline_y as f32,
            );
            let off = direction.cross(pos) as f64;
            dists.push(off);
            if off < mn {
                mn = off;
            }
            if off > mx {
                mx = off;
            }
        }
        let q = self.disp_quant_factor;
        let mut st = Stats::new(int_cast_rounded(mn / q), int_cast_rounded(mx / q));
        for d in &dists {
            st.add(int_cast_rounded(d / q), 1);
        }
        for (key, _) in st.top_n_modes(K_MAX_DISPLACEMENTS_MODES) {
            self.displacement_modes.push(q * key as f64);
        }
    }
    fn fit_constrained_if_better(
        &mut self,
        direction: FCoord,
        cheat_allowance: f64,
        target_offset: f64,
    ) {
        let halfrange = self.fit_halfrange * direction.length() as f64;
        let (err, line_pt) = self.fitter.constrained_fit(
            direction,
            target_offset - halfrange,
            target_offset + halfrange,
        );
        let new_error = err - cheat_allowance;
        let old_angle = self.angle();
        let new_angle = direction.angle() as f64;
        let new_good = new_error <= self.max_baseline_error
            && (cheat_allowance > 0.0 || self.fitter.sufficient_points());
        if new_error <= self.error
            || (!self.good && new_good)
            || (new_angle - old_angle).abs() > K_MAX_SKEW_DEVIATION
        {
            self.error = new_error;
            self.pt1 = FCoord::from_i(line_pt);
            self.pt2 = self.pt1 + direction;
            self.good = new_good;
        }
    }
}

fn spacing_model_error(perp_disp: f64, line_spacing: f64, line_offset: f64) -> f64 {
    let multiple = int_cast_rounded((perp_disp - line_offset) / line_spacing);
    let model_y = line_spacing * multiple as f64 + line_offset;
    (perp_disp - model_y).abs()
}

struct BaselineBlock {
    tb: u32,
    non_text: bool,
    good_skew_angle: bool,
    skew_angle: f64,
    line_spacing: f64,
    line_offset: f64,
    model_error: f64,
    rows: Vec<BaselineRow>,
}

impl BaselineBlock {
    fn new(h: &mut Heap, non_text: bool, tb: u32) -> BaselineBlock {
        let ls = h.to_blocks[tb as usize].line_spacing as f64;
        let mut rows = Vec::new();
        for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
            let bl = h.rows[r as usize].blobs;
            // boxes are read in place (the sort only relinks the list)
            let bb = &h.bb;
            h.bbl.sort(bl, |a, b| {
                let (la, lb) = (bb[a as usize].bx.l, bb[b as usize].bx.l);
                (la > lb) as i32 - (la < lb) as i32
            });
            rows.push(BaselineRow::new(h, ls, r));
        }
        BaselineBlock {
            tb,
            non_text,
            good_skew_angle: false,
            skew_angle: 0.0,
            line_spacing: ls,
            line_offset: 0.0,
            model_error: 0.0,
            rows,
        }
    }

    fn fit_baselines_and_find_skew(&mut self, h: &mut Heap, use_box_bottoms: bool) -> bool {
        if self.non_text {
            return false;
        }
        let mut angles = Vec::new();
        for row in &mut self.rows {
            if row.fit_baseline(h, use_box_bottoms) {
                angles.push(row.angle());
            }
        }
        self.finish_skew(angles)
    }

    /// The block skew from its good rows' angles (end of `FitBaselinesAndFindSkew`).
    fn finish_skew(&mut self, mut angles: Vec<f64>) -> bool {
        if !angles.is_empty() {
            self.skew_angle = median_of_circular_values(&mut angles);
            self.good_skew_angle = true;
        } else {
            self.skew_angle = 0.0;
            self.good_skew_angle = false;
        }
        self.good_skew_angle
    }

    fn parallelize_baselines(&mut self, h: &Heap, default_block_skew: f64) {
        if self.non_text {
            return;
        }
        if !self.good_skew_angle {
            self.skew_angle = default_block_skew;
        }
        let direction = FCoord::new(self.skew_angle.cos() as f32, self.skew_angle.sin() as f32);
        for row in &mut self.rows {
            row.adjust_to_parallel(h, direction);
        }
        if self.rows.len() < 3 || !self.compute_line_spacing() {
            return;
        }
        let mut best_row = 0usize;
        let mut best_error = spacing_model_error(
            self.rows[0].perp_disp(direction),
            self.line_spacing,
            self.line_offset,
        );
        for r in 1..self.rows.len() {
            let error = spacing_model_error(
                self.rows[r].perp_disp(direction),
                self.line_spacing,
                self.line_offset,
            );
            if error < best_error {
                best_error = error;
                best_row = r;
            }
        }
        let mut offset = self.line_offset;
        for r in best_row + 1..self.rows.len() {
            offset = self.rows[r].adjust_to_grid(h, direction, self.line_spacing, offset);
        }
        offset = self.line_offset;
        let mut r = best_row as i64 - 1;
        while r >= 0 {
            offset = self.rows[r as usize].adjust_to_grid(h, direction, self.line_spacing, offset);
            r -= 1;
        }
    }

    fn setup_block_parameters(&self, h: &mut Heap) {
        let b = &mut h.to_blocks[self.tb as usize];
        if self.line_spacing > 0.0 {
            let min_spacing = b.line_spacing.min(self.line_spacing as f32);
            if min_spacing < b.line_size {
                b.line_size = min_spacing;
            }
            b.line_spacing = self.line_spacing as f32;
            b.baseline_offset = self.line_offset as f32;
            b.max_blob_size = (self.line_spacing * K_MAX_BLOB_SIZE_MULTIPLE) as f32;
        }
        for row in &self.rows {
            row.setup_old_line_parameters(h);
        }
    }

    fn compute_line_spacing(&mut self) -> bool {
        let direction = FCoord::new(self.skew_angle.cos() as f32, self.skew_angle.sin() as f32);
        let positions = self.compute_baseline_positions(direction);
        if positions.len() < 2 {
            return false;
        }
        self.estimate_line_spacing();
        self.refine_line_spacing(&positions);
        let max_baseline_error = K_MAX_BASELINE_ERROR * self.line_spacing;
        let (mut non_trivial_gaps, mut fitting_gaps) = (0, 0);
        for i in 1..positions.len() {
            let row_gap = (positions[i - 1] - positions[i]).abs();
            if row_gap > max_baseline_error {
                non_trivial_gaps += 1;
                if (row_gap - self.line_spacing).abs() <= max_baseline_error {
                    fitting_gaps += 1;
                }
            }
        }
        fitting_gaps as f64 > non_trivial_gaps as f64 * K_MIN_FITTING_LINESPACINGS
    }

    fn compute_baseline_positions(&self, direction: FCoord) -> Vec<f64> {
        self.rows
            .iter()
            .map(|row| {
                let x_middle = (row.bounding_box.l + row.bounding_box.r) as f32 / 2.0;
                let row_pos = FCoord::new(x_middle, row.straight_y_at_x(x_middle as f64) as f32);
                direction.cross(row_pos) as f64
            })
            .collect()
    }

    fn estimate_line_spacing(&mut self) {
        let mut spacings: Vec<f32> = Vec::new();
        for r in 0..self.rows.len() {
            let row = &self.rows[r];
            if row.angle().abs() > PI * 0.25 {
                continue;
            }
            let row_box = row.bounding_box;
            let mut r2 = r + 1;
            while r2 < self.rows.len() && !row_box.major_x_overlap(&self.rows[r2].bounding_box) {
                r2 += 1;
            }
            if r2 < self.rows.len() {
                let row2 = &self.rows[r2];
                if row2.angle().abs() > PI * 0.25 {
                    continue;
                }
                spacings.push(row.space_between(row2) as f32);
            }
        }
        if !spacings.is_empty() {
            let mi = spacings.len() / 2;
            super::sort::nth_element(&mut spacings, mi, |a, b| a < b);
            self.line_spacing = spacings[mi] as f64;
        }
    }

    fn refine_line_spacing(&mut self, positions: &[f64]) {
        let mut spacings = [0f64; 3];
        let mut offsets = [0f64; 3];
        let mut errors = [0f64; 3];
        let mut index_range = 0;
        errors[0] = self.fit_line_spacing_model(
            positions,
            self.line_spacing,
            &mut spacings[0],
            &mut offsets[0],
            Some(&mut index_range),
        );
        if index_range > 1 {
            let spacing_plus = self.line_spacing / (1.0 + 1.0 / index_range as f64);
            errors[1] = self.fit_line_spacing_model(
                positions,
                spacing_plus,
                &mut spacings[1],
                &mut offsets[1],
                None,
            );
            let spacing_minus = self.line_spacing / (1.0 - 1.0 / index_range as f64);
            errors[2] = self.fit_line_spacing_model(
                positions,
                spacing_minus,
                &mut spacings[2],
                &mut offsets[2],
                None,
            );
            for i in 1..=2 {
                if errors[i] < errors[0] {
                    spacings[0] = spacings[i];
                    offsets[0] = offsets[i];
                    errors[0] = errors[i];
                }
            }
        }
        if spacings[0] > 0.0 {
            self.line_spacing = spacings[0];
            self.line_offset = offsets[0];
            self.model_error = errors[0];
        }
    }

    fn fit_line_spacing_model(
        &self,
        positions: &[f64],
        m_in: f64,
        m_out: &mut f64,
        c_out: &mut f64,
        index_delta: Option<&mut i32>,
    ) -> f64 {
        if m_in == 0.0 || positions.len() < 2 {
            *m_out = m_in;
            *c_out = 0.0;
            if let Some(d) = index_delta {
                *d = 0;
            }
            return 0.0;
        }
        let mut offsets: Vec<f64> = positions.iter().map(|p| p % m_in).collect();
        let median_offset = median_of_circular_values(&mut offsets);
        let mut llsq = Llsq::default();
        let (mut min_index, mut max_index) = (i32::MAX, -i32::MAX);
        for &y_pos in positions {
            let row_index = int_cast_rounded((y_pos - median_offset) / m_in);
            if row_index < min_index {
                min_index = row_index;
            }
            if row_index > max_index {
                max_index = row_index;
            }
            llsq.add(row_index as f64, y_pos);
        }
        *m_out = llsq.m();
        if *m_out != 0.0 {
            let mut offs: Vec<f64> = positions.iter().map(|p| p % *m_out).collect();
            *c_out = median_of_circular_values(&mut offs);
        } else {
            *c_out = 0.0;
        }
        if let Some(d) = index_delta {
            *d = max_index - min_index;
        }
        llsq.rms(*m_out, llsq.c(*m_out))
    }

    fn prepare_for_spline_fitting(&self, h: &mut Heap) {
        if self.non_text {
            return;
        }
        // textord_heavy_nr off: no vigorous_noise_removal
        let rotation = FCoord::new(1.0, 0.0);
        let gradient = self.skew_angle.tan();
        separate_underlines(h, self.tb, gradient as f32, rotation);
        pre_associate_blobs(h, self.tb);
    }

    fn fit_baseline_splines(&self, h: &mut Heap, enable_splines: bool) {
        let gradient = self.skew_angle.tan();
        if enable_splines {
            make_spline_rows(h, self.tb, gradient as f32);
        } else {
            let tb = self.tb;
            let bb = h.ocr.blocks[h.to_blocks[tb as usize].block as usize].bx;
            let ls = h.to_blocks[tb as usize].line_size;
            for r in h.rowl.ids(h.to_blocks[tb as usize].rows) {
                let (m, c) = (h.rows[r as usize].m, h.rows[r as usize].c);
                h.rows[r as usize].baseline =
                    QSpline::from_coeffs(&[bb.l, bb.r], &[(0.0, m as f64, c as f64)]);
                compute_row_xheight(h, tb, r, m, ls as i32);
            }
        }
        compute_block_xheight(h, self.tb, gradient as f32);
        let xh = h.to_blocks[self.tb as usize].xheight;
        let blk = h.to_blocks[self.tb as usize].block;
        h.ocr.blocks[blk as usize].xheight = xh as i32;
        // textord_restore_underlines
        super::underlin::restore_underlined_blobs(h, self.tb);
    }
}

/// `BaselineDetect::ComputeStraightBaselines` + `ComputeBaselineSplinesAndXheights`.
/// `page_skew`: the reskew passed to textord; `enable_splines` = pageseg_mode != PSM_RAW_LINE.
pub fn baseline_detect(
    h: &mut Heap,
    tbs: &[u32],
    page_skew: FCoord,
    use_box_bottoms: bool,
    enable_splines: bool,
) {
    let mut blocks: Vec<BaselineBlock> = tbs
        .iter()
        .map(|&tb| {
            let non_text = !h.ocr.blocks[h.to_blocks[tb as usize].block as usize].is_text();
            BaselineBlock::new(h, non_text, tb)
        })
        .collect();
    // ComputeStraightBaselines. The rows' fits are independent: each reads only its own blobs, whose
    // baseline positions (written by FitBaseline, per blob) are estimated first. Estimates and fits run in
    // parallel; the results are used in block/row order.
    let fit_rows: Vec<(usize, usize)> = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.non_text)
        .flat_map(|(bi, b)| (0..b.rows.len()).map(move |ri| (bi, ri)))
        .collect();
    if !use_box_bottoms {
        let blobs: Vec<u32> = fit_rows
            .iter()
            .flat_map(|&(bi, ri)| h.bbl.ids(h.rows[blocks[bi].rows[ri].row as usize].blobs))
            .collect();
        let hr: &Heap = h;
        let ys = super::par::map(&blobs, 256, |&b| hr.estimated_baseline_position(b));
        for (&b, y) in blobs.iter().zip(ys) {
            h.bb[b as usize].baseline_y = y;
        }
    }
    let hr: &Heap = h;
    let blocks_r = &blocks;
    let fitted = super::par::map(&fit_rows, 4, |&(bi, ri)| {
        let mut r = blocks_r[bi].rows[ri].clone();
        let good = r.fit_baseline_estimated(hr);
        (r, good)
    });
    let mut fitted = fitted.into_iter();
    let mut block_skew_angles = Vec::new();
    for b in &mut blocks {
        if b.non_text {
            continue;
        }
        let mut angles = Vec::new();
        for row in b.rows.iter_mut() {
            let (r, good) = fitted.next().expect("one fit per row");
            *row = r;
            if good {
                angles.push(row.angle());
            }
        }
        if b.finish_skew(angles) {
            block_skew_angles.push(b.skew_angle);
        }
    }
    let mut default_block_skew = page_skew.angle() as f64;
    if !block_skew_angles.is_empty() {
        default_block_skew = median_of_circular_values(&mut block_skew_angles);
    }
    for b in &mut blocks {
        b.parallelize_baselines(h, default_block_skew);
        b.setup_block_parameters(h);
    }
    // ComputeBaselineSplinesAndXheights
    for b in &blocks {
        if enable_splines {
            b.prepare_for_spline_fitting(h);
        }
        b.fit_baseline_splines(h, enable_splines);
    }
}
