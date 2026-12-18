// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/colpartition.cpp, src/textord/colpartition.h
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Port of colpartition.h/.cpp: ColPartition (a group of blobs in a horizontal slice of the page; finally
//! approximately a text line) and the ColPartition_LIST / ColPartition_CLIST stores.
//!
//! In Tesseract partitions are traversed via pointers; here they are held by id (u32) in the `Parts` arena.
//! The slot of a deleted partition is not reused (pointer comparisons remain valid).
//! Blobs are accessed via `&mut [BlobNBox]` (Heap::bb).
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::bbgrid::{sort_by_box_bottom, sort_by_box_left};
use super::blobbox::{BlobNBox, FlowType, RegionType, dominates_in_merge};
use super::elist::{CLinks, EIt, Links, ListId, NIL};
use super::geom::{DetLineFit, ICoord, Stats, TBox};
use super::ocr::PolyType;
use crate::act::ContractFma;

pub const K_MAX_SPACING_DRIFT: f64 = 1.0 / 72.0;
pub const K_MAX_TOP_SPACING_FRACTION: f64 = 0.25;
pub const K_MAX_SAME_BLOCK_LINE_SPACING: f64 = 3.0;
pub const K_MAX_SIZE_RATIO: f64 = 1.5;
pub const K_MAX_LEADER_GAP_FRACTION_OF_MAX: f64 = 0.25;
pub const K_MAX_LEADER_GAP_FRACTION_OF_MIN: f64 = 0.5;
pub const K_MIN_LEADER_COUNT: i32 = 5;
pub const K_MIN_STRONG_TEXT_VALUE: i32 = 6;
pub const K_MIN_CHAIN_TEXT_VALUE: i32 = 3;
pub const K_HORZ_STRONG_TEXTLINE_COUNT: i32 = 8;
pub const K_HORZ_STRONG_TEXTLINE_HEIGHT: i32 = 10;
pub const K_HORZ_STRONG_TEXTLINE_ASPECT: i32 = 5;
pub const K_MAX_BASELINE_ERROR: f64 = 0.4375;
pub const K_MIN_BASELINE_COVERAGE: f64 = 0.5;
/// tabfind.h `kColumnWidthFactor`
pub const K_COLUMN_WIDTH_FACTOR: i32 = 20;
/// BSTT_COUNT
pub const BSTT_COUNT: usize = 6;

/// ColumnSpanningType
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Noise,
    Flowing,
    Heading,
    Pullout,
}

/// `NearlyEqual<int>`
#[inline]
pub fn nearly_equal(x: i32, y: i32, tol: i32) -> bool {
    let d = x.wrapping_sub(y);
    d <= tol && d.wrapping_neg() <= tol
}
#[inline]
pub fn nearly_equal_f32(x: f32, y: f32, tol: f32) -> bool {
    let d = x - y;
    d <= tol && -d <= tol
}
#[inline]
pub fn nearly_equal_f64(x: f64, y: f64, tol: f64) -> bool {
    let d = x - y;
    d <= tol && -d <= tol
}

/// int16 truncation (ICOORD constructor)
#[inline]
pub fn w16(v: i32) -> i32 {
    v as i16 as i32
}

/// `TabVector::SortKey(vertical, x, y)`: ICOORD(x, y) * vertical (with int16 truncation)
#[inline]
pub fn sort_key(vertical: ICoord, x: i32, y: i32) -> i32 {
    let (px, py) = (w16(x), w16(y));
    px.wrapping_mul(vertical.y)
        .wrapping_sub(py.wrapping_mul(vertical.x))
}
/// `TabVector::XAtY(vertical, sort_key, y)`
#[inline]
pub fn x_at_y_key(vertical: ICoord, key: i32, y: i32) -> i32 {
    if vertical.y != 0 {
        (vertical.x.wrapping_mul(y).wrapping_add(key)) / vertical.y
    } else {
        key
    }
}

/// `TabFind::DifferentSizes`
pub fn different_sizes(size1: i32, size2: i32) -> bool {
    size1 > size2 * 2 || size2 > size1 * 2
}
/// `TabFind::VeryDifferentSizes`
pub fn very_different_sizes(size1: i32, size2: i32) -> bool {
    size1 > size2 * 5 || size2 > size1 * 5
}

// ------------------------------------------------------------------ BLOBNBOX helpers
/// `BLOBNBOX::IsLineType`
pub fn is_line_type(t: RegionType) -> bool {
    t == RegionType::HLine || t == RegionType::VLine
}
/// `BLOBNBOX::UnMergeableType`
pub fn unmergeable_type(t: RegionType) -> bool {
    is_line_type(t) || t == RegionType::RectImage || t == RegionType::PolyImage
}
/// `BLOBNBOX::IsImageType`
pub fn is_image_type(t: RegionType) -> bool {
    t == RegionType::RectImage || t == RegionType::PolyImage
}
/// `BLOBNBOX::IsTextType`
pub fn is_text_type(t: RegionType) -> bool {
    t == RegionType::Text || t == RegionType::VertText
}

impl BlobNBox {
    /// `GoodTextBlob`
    pub fn good_text_blob(&self) -> i32 {
        self.good_stroke_neighbours.iter().filter(|&&g| g).count() as i32
    }
    /// `NoisyNeighbours`
    pub fn noisy_neighbours(bb: &[BlobNBox], id: u32) -> i32 {
        bb[id as usize]
            .neighbours
            .iter()
            .filter(|&&n| n != NIL && bb[n as usize].region_type == RegionType::Noise)
            .count() as i32
    }
    /// `MatchingStrokeWidth`
    pub fn matching_stroke_width(
        &self,
        other: &BlobNBox,
        fractional_tolerance: f64,
        constant_tolerance: f64,
    ) -> bool {
        let p_width = self.area_stroke_width as f64;
        let n_p_width = other.area_stroke_width as f64;
        let h_tolerance =
            (self.horz_stroke_width as f64).fma_c(fractional_tolerance, constant_tolerance) as f32;
        let v_tolerance =
            (self.vert_stroke_width as f64).fma_c(fractional_tolerance, constant_tolerance) as f32;
        let p_tolerance = p_width.fma_c(fractional_tolerance, constant_tolerance);
        let h_zero = self.horz_stroke_width == 0.0 || other.horz_stroke_width == 0.0;
        let v_zero = self.vert_stroke_width == 0.0 || other.vert_stroke_width == 0.0;
        let h_ok = !h_zero
            && nearly_equal_f32(self.horz_stroke_width, other.horz_stroke_width, h_tolerance);
        let v_ok = !v_zero
            && nearly_equal_f32(self.vert_stroke_width, other.vert_stroke_width, v_tolerance);
        let p_ok = h_zero && v_zero && nearly_equal_f64(p_width, n_p_width, p_tolerance);
        p_ok || ((v_ok || h_ok) && (h_ok || h_zero) && (v_ok || v_zero))
    }
    /// `ConfirmNoTabViolation`
    pub fn confirm_no_tab_violation(&self, other: &BlobNBox) -> bool {
        let (b, o) = (&self.bx, &other.bx);
        if b.l < o.l && b.l < other.left_rule {
            return false;
        }
        if o.l < b.l && o.l < self.left_rule {
            return false;
        }
        if b.r > o.r && b.r > other.right_rule {
            return false;
        }
        if o.r > b.r && o.r > self.right_rule {
            return false;
        }
        true
    }
    /// `DeletableNoise`
    pub fn deletable(&self) -> bool {
        self.owner == NIL && self.region_type == RegionType::Noise
    }
}

// ------------------------------------------------------------------ DPPoint
/// dppoint.h/.cpp: simple dynamic programming point
#[derive(Clone, Copy, Debug)]
pub struct DpPoint {
    pub local_cost: i32,
    pub total_cost: i32,
    pub total_steps: i32,
    pub best_prev: i32,
    n: i32,
    sig_x: i32,
    sig_xsq: i64,
}
impl Default for DpPoint {
    fn default() -> Self {
        DpPoint {
            local_cost: 0,
            total_cost: i32::MAX,
            total_steps: 1,
            best_prev: -1,
            n: 0,
            sig_x: 0,
            sig_xsq: 0,
        }
    }
}
impl DpPoint {
    fn update_if_better(
        &mut self,
        cost: i64,
        steps: i32,
        prev: i32,
        n: i32,
        sig_x: i32,
        sig_xsq: i64,
    ) {
        if cost < self.total_cost as i64 {
            self.total_cost = cost as i32;
            self.total_steps = steps;
            self.best_prev = prev;
            self.n = n;
            self.sig_x = sig_x;
            self.sig_xsq = sig_xsq;
        }
    }
    /// `CostWithVariance`
    fn cost_with_variance(pts: &mut [DpPoint], i: usize, prev: Option<usize>) -> i64 {
        match prev {
            None => {
                pts[i].update_if_better(0, 1, -1, 0, 0, 0);
                0
            }
            Some(p) if p == i => {
                pts[i].update_if_better(0, 1, -1, 0, 0, 0);
                0
            }
            Some(p) => {
                let pr = pts[p];
                let delta = (i - p) as i32;
                let n = pr.n + 1;
                let sig_x = pr.sig_x.wrapping_add(delta);
                let sig_xsq = pr.sig_xsq + delta as i64 * delta as i64;
                let mut cost = (sig_xsq - (sig_x.wrapping_mul(sig_x) / n) as i64) / n as i64;
                cost += pr.total_cost as i64;
                pts[i].update_if_better(cost, pr.total_steps + 1, p as i32, n, sig_x, sig_xsq);
                cost
            }
        }
    }
    /// `DPPoint::Solve(min_step, max_step, debug, CostWithVariance, size, points)`: best end index
    pub fn solve(min_step: i32, max_step: i32, pts: &mut [DpPoint]) -> Option<usize> {
        let size = pts.len() as i32;
        if size <= 0 || max_step < min_step || min_step >= size {
            return None;
        }
        for i in 0..size as usize {
            for offset in min_step..=max_step {
                let prev = if offset as usize <= i {
                    Some(i - offset as usize)
                } else {
                    None
                };
                let new_cost = DpPoint::cost_with_variance(pts, i, prev);
                if pts[i].best_prev >= 0
                    && offset > min_step * 2
                    && new_cost > pts[i].total_cost as i64
                {
                    break;
                }
            }
            pts[i].total_cost = pts[i].total_cost.wrapping_add(pts[i].local_cost);
        }
        let mut best_cost = pts[(size - 1) as usize].total_cost;
        let mut best_end = size - 1;
        let mut end = best_end - 1;
        while end >= size - min_step {
            let cost = pts[end as usize].total_cost;
            if cost < best_cost {
                best_cost = cost;
                best_end = end;
            }
            end -= 1;
        }
        Some(best_end as usize)
    }
}

// ------------------------------------------------------------------ ColPartition
#[derive(Clone, Debug)]
pub struct ColPartition {
    pub alive: bool,
    pub left_margin: i32,
    pub right_margin: i32,
    pub bounding_box: TBox,
    pub median_bottom: i32,
    pub median_top: i32,
    pub median_height: i32,
    pub median_left: i32,
    pub median_right: i32,
    pub median_width: i32,
    pub blob_type: RegionType,
    pub flow: FlowType,
    pub good_blob_score: i32,
    pub good_width: bool,
    pub good_column: bool,
    pub left_key_tab: bool,
    pub right_key_tab: bool,
    pub left_key: i32,
    pub right_key: i32,
    pub type_: PolyType,
    pub vertical: ICoord,
    /// BLOBNBOX_CLIST (Parts::cl)
    pub boxes: ListId,
    /// ColPartition_CLIST (Parts::cl)
    pub upper_partners: ListId,
    pub lower_partners: ListId,
    /// WorkingPartSet id (NIL = none)
    pub working_set: u32,
    /// ColPartitionSet id (NIL = none)
    pub column_set: u32,
    pub last_add_was_vertical: bool,
    pub block_owned: bool,
    pub desperately_merged: bool,
    pub owns_blobs: bool,
    pub first_column: i32,
    pub last_column: i32,
    pub side_step: i32,
    pub top_spacing: i32,
    pub bottom_spacing: i32,
    pub nearest_neighbor_above: u32,
    pub nearest_neighbor_below: u32,
    pub space_above: i32,
    pub space_below: i32,
    pub space_to_left: i32,
    pub space_to_right: i32,
    pub special_blobs_densities: [f32; BSTT_COUNT],
    pub type_before_table: PolyType,
    pub inside_table_column: bool,
}

impl ColPartition {
    pub fn mid_y(&self) -> i32 {
        (self.bounding_box.t + self.bounding_box.b) / 2
    }
    pub fn median_y(&self) -> i32 {
        (self.median_top + self.median_bottom) / 2
    }
    pub fn mid_x(&self) -> i32 {
        (self.bounding_box.l + self.bounding_box.r) / 2
    }
    pub fn sort_key(&self, x: i32, y: i32) -> i32 {
        sort_key(self.vertical, x, y)
    }
    pub fn x_at_y(&self, key: i32, y: i32) -> i32 {
        x_at_y_key(self.vertical, key, y)
    }
    pub fn key_width(&self, left_key: i32, right_key: i32) -> i32 {
        (right_key - left_key) / self.vertical.y
    }
    pub fn column_width(&self) -> i32 {
        self.key_width(self.left_key, self.right_key)
    }
    pub fn box_left_key(&self) -> i32 {
        self.sort_key(self.bounding_box.l, self.mid_y())
    }
    pub fn box_right_key(&self) -> i32 {
        self.sort_key(self.bounding_box.r, self.mid_y())
    }
    pub fn left_at_y(&self, y: i32) -> i32 {
        self.x_at_y(self.left_key, y)
    }
    pub fn right_at_y(&self, y: i32) -> i32 {
        self.x_at_y(self.right_key, y)
    }
    pub fn is_left_of(&self, o: &ColPartition) -> bool {
        self.bounding_box.r < o.bounding_box.r
    }
    pub fn column_contains(&self, x: i32, y: i32) -> bool {
        self.left_at_y(y) - 1 <= x && x <= self.right_at_y(y) + 1
    }
    pub fn h_overlaps(&self, o: &ColPartition) -> bool {
        self.bounding_box.x_overlap(&o.bounding_box)
    }
    pub fn v_overlaps(&self, o: &ColPartition) -> bool {
        self.bounding_box.y_gap(&o.bounding_box) < 0
    }
    pub fn v_core_overlap(&self, o: &ColPartition) -> i32 {
        if self.median_bottom == i32::MAX || o.median_bottom == i32::MAX {
            return 0;
        }
        self.median_top.min(o.median_top) - self.median_bottom.max(o.median_bottom)
    }
    pub fn h_core_overlap(&self, o: &ColPartition) -> i32 {
        self.median_right.min(o.median_right) - self.median_left.max(o.median_left)
    }
    pub fn v_significant_core_overlap(&self, o: &ColPartition) -> bool {
        if self.median_bottom == i32::MAX || o.median_bottom == i32::MAX {
            return false;
        }
        let overlap = self.v_core_overlap(o);
        let height = (self.median_top - self.median_bottom).min(o.median_top - o.median_bottom);
        overlap * 3 > height
    }
    pub fn within_same_margins(&self, o: &ColPartition) -> bool {
        self.left_margin <= o.bounding_box.l
            && self.bounding_box.l >= o.left_margin
            && self.bounding_box.r <= o.right_margin
            && self.right_margin >= o.bounding_box.r
    }
    pub fn types_match_t(t1: RegionType, t2: RegionType) -> bool {
        (t1 == t2 || t1 == RegionType::Unknown || t2 == RegionType::Unknown)
            && !is_line_type(t1)
            && !is_line_type(t2)
    }
    pub fn types_match(&self, o: &ColPartition) -> bool {
        ColPartition::types_match_t(self.blob_type, o.blob_type)
    }
    pub fn types_similar(t1: PolyType, t2: PolyType) -> bool {
        t1 == t2
            || (t1 == PolyType::FlowingText && t2 == PolyType::InlineEquation)
            || (t2 == PolyType::FlowingText && t1 == PolyType::InlineEquation)
    }
    pub fn is_line_type(&self) -> bool {
        self.type_.is_line()
    }
    pub fn is_image_type(&self) -> bool {
        self.type_.is_image()
    }
    pub fn is_text_type(&self) -> bool {
        self.type_.is_text()
    }
    pub fn is_pullout_type(&self) -> bool {
        self.type_ == PolyType::PulloutImage || self.type_ == PolyType::PulloutText
    }
    pub fn is_vertical_type(&self) -> bool {
        self.blob_type == RegionType::VertText || self.blob_type == RegionType::VLine
    }
    pub fn is_horizontal_type(&self) -> bool {
        self.blob_type == RegionType::Text || self.blob_type == RegionType::HLine
    }
    pub fn is_unmergeable_type(&self) -> bool {
        unmergeable_type(self.blob_type) || self.type_ == PolyType::Noise
    }
    pub fn is_vertical_line(&self) -> bool {
        self.is_vertical_type() && self.is_line_type()
    }
    pub fn is_horizontal_line(&self) -> bool {
        self.is_horizontal_type() && self.is_line_type()
    }
    pub fn set_table_type(&mut self) {
        if self.type_ != PolyType::Table {
            self.type_before_table = self.type_;
            self.type_ = PolyType::Table;
        }
    }
    pub fn clear_table_type(&mut self) {
        if self.type_ == PolyType::Table {
            self.type_ = self.type_before_table;
        }
    }
    pub fn is_in_same_column_as(&self, part: &ColPartition) -> bool {
        self.last_column >= part.first_column && self.first_column <= part.last_column
    }
    /// `SortByBBox`
    pub fn sort_by_bbox(p1: &ColPartition, p2: &ColPartition) -> i32 {
        let (b1, b2) = (&p1.bounding_box, &p2.bounding_box);
        let mid_y1 = b1.y_middle();
        let mid_y2 = b2.y_middle();
        if (b2.b <= mid_y1 && mid_y1 <= b2.t) || (b1.b <= mid_y2 && mid_y2 <= b1.t) {
            return b1.x_middle() - b2.x_middle();
        }
        mid_y2 - mid_y1
    }
    /// `MatchingColumns`
    pub fn matching_columns(&self, o: &ColPartition) -> bool {
        let y = (self.mid_y() + o.mid_y()) / 2;
        if !nearly_equal(
            o.left_at_y(y) / K_COLUMN_WIDTH_FACTOR,
            self.left_at_y(y) / K_COLUMN_WIDTH_FACTOR,
            1,
        ) {
            return false;
        }
        if !nearly_equal(
            o.right_at_y(y) / K_COLUMN_WIDTH_FACTOR,
            self.right_at_y(y) / K_COLUMN_WIDTH_FACTOR,
            1,
        ) {
            return false;
        }
        true
    }
    /// `MatchingSizes`
    pub fn matching_sizes(&self, o: &ColPartition) -> bool {
        if self.blob_type == RegionType::VertText || o.blob_type == RegionType::VertText {
            !different_sizes(self.median_width, o.median_width)
        } else {
            !different_sizes(self.median_height, o.median_height)
        }
    }
    /// `SetLeftTab` (the tab vector's sort_key)
    pub fn set_left_tab(&mut self, tab_key: Option<i32>) {
        if let Some(k) = tab_key {
            self.left_key = k;
            self.left_key_tab = self.left_key <= self.box_left_key();
        } else {
            self.left_key_tab = false;
        }
        if !self.left_key_tab {
            self.left_key = self.box_left_key();
        }
    }
    /// `SetRightTab`
    pub fn set_right_tab(&mut self, tab_key: Option<i32>) {
        if let Some(k) = tab_key {
            self.right_key = k;
            self.right_key_tab = self.right_key >= self.box_right_key();
        } else {
            self.right_key_tab = false;
        }
        if !self.right_key_tab {
            self.right_key = self.box_right_key();
        }
    }
    /// `CopyLeftTab`
    pub fn copy_left_tab(&mut self, src: &ColPartition, take_box: bool) {
        self.left_key_tab = if take_box { false } else { src.left_key_tab };
        if self.left_key_tab {
            self.left_key = src.left_key;
        } else {
            let x = self.x_at_y(src.box_left_key(), self.mid_y());
            self.bounding_box.set_left(x);
            self.left_key = self.box_left_key();
        }
        if self.left_margin > self.bounding_box.l {
            self.left_margin = src.left_margin;
        }
    }
    /// `CopyRightTab`
    pub fn copy_right_tab(&mut self, src: &ColPartition, take_box: bool) {
        self.right_key_tab = if take_box { false } else { src.right_key_tab };
        if self.right_key_tab {
            self.right_key = src.right_key;
        } else {
            let x = self.x_at_y(src.box_right_key(), self.mid_y());
            self.bounding_box.set_right(x);
            self.right_key = self.box_right_key();
        }
        if self.right_margin < self.bounding_box.r {
            self.right_margin = src.right_margin;
        }
    }
    /// `PartitionType`
    pub fn partition_type(&self, mut flow: Span) -> PolyType {
        use RegionType as R;
        if flow == Span::Noise {
            if self.blob_type != R::HLine
                && self.blob_type != R::VLine
                && self.blob_type != R::RectImage
                && self.blob_type != R::VertText
            {
                return PolyType::Noise;
            }
            flow = Span::Flowing;
        }
        match self.blob_type {
            R::Noise => PolyType::Noise,
            R::HLine => PolyType::HorzLine,
            R::VLine => PolyType::VertLine,
            R::RectImage | R::PolyImage => match flow {
                Span::Flowing => PolyType::FlowingImage,
                Span::Heading => PolyType::HeadingImage,
                Span::Pullout => PolyType::PulloutImage,
                Span::Noise => panic!("Undefined flow type for image!"),
            },
            R::VertText => PolyType::VerticalText,
            _ => match flow {
                Span::Flowing => PolyType::FlowingText,
                Span::Heading => PolyType::HeadingText,
                Span::Pullout => PolyType::PulloutText,
                Span::Noise => panic!("Undefined flow type for text!"),
            },
        }
    }
    /// `SpacingEqual`
    pub fn spacing_equal(&self, spacing: i32, resolution: i32) -> bool {
        let bottom_error = self.bottom_spacing_margin(resolution);
        let top_error = self.top_spacing_margin(resolution);
        nearly_equal(self.bottom_spacing, spacing, bottom_error)
            && nearly_equal(self.top_spacing, spacing, top_error)
    }
    /// `SpacingsEqual`
    pub fn spacings_equal(&self, o: &ColPartition, resolution: i32) -> bool {
        let bottom_error = self
            .bottom_spacing_margin(resolution)
            .max(o.bottom_spacing_margin(resolution));
        let top_error = self
            .top_spacing_margin(resolution)
            .max(o.top_spacing_margin(resolution));
        nearly_equal(self.bottom_spacing, o.bottom_spacing, bottom_error)
            && (nearly_equal(self.top_spacing, o.top_spacing, top_error)
                || nearly_equal(
                    self.top_spacing + o.top_spacing,
                    self.bottom_spacing * 2,
                    bottom_error,
                ))
    }
    /// `SummedSpacingOK`
    pub fn summed_spacing_ok(&self, o: &ColPartition, spacing: i32, resolution: i32) -> bool {
        let bottom_error = self
            .bottom_spacing_margin(resolution)
            .max(o.bottom_spacing_margin(resolution));
        let top_error = self
            .top_spacing_margin(resolution)
            .max(o.top_spacing_margin(resolution));
        let bottom_total = self.bottom_spacing + o.bottom_spacing;
        let top_total = self.top_spacing + o.top_spacing;
        (nearly_equal(spacing, bottom_total, bottom_error)
            && nearly_equal(spacing, top_total, top_error))
            || (nearly_equal(spacing * 2, bottom_total, bottom_error)
                && nearly_equal(spacing * 2, top_total, top_error))
    }
    pub fn bottom_spacing_margin(&self, resolution: i32) -> i32 {
        (K_MAX_SPACING_DRIFT * resolution as f64 + 0.5) as i32 + self.side_step
    }
    pub fn top_spacing_margin(&self, resolution: i32) -> i32 {
        (K_MAX_TOP_SPACING_FRACTION * self.median_height as f64 + 0.5) as i32
            + self.bottom_spacing_margin(resolution)
    }
    pub fn sizes_similar(&self, o: &ColPartition) -> bool {
        self.median_height as f64 <= o.median_height as f64 * K_MAX_SIZE_RATIO
            && o.median_height as f64 <= self.median_height as f64 * K_MAX_SIZE_RATIO
    }
    /// `ThisPartitionBetter`
    pub fn this_partition_better(&self, bx: &TBox, other: &ColPartition) -> bool {
        let (left, right) = (bx.l, bx.r);
        if left < self.left_margin || right > self.right_margin {
            return false;
        }
        if left < other.left_margin || right > other.right_margin {
            return true;
        }
        let (top, bottom) = (bx.t, bx.b);
        let this_overlap = top.min(self.median_top) - bottom.max(self.median_bottom);
        let other_overlap = top.min(other.median_top) - bottom.max(other.median_bottom);
        let this_miss = self.median_top - self.median_bottom - this_overlap;
        let other_miss = other.median_top - other.median_bottom - other_overlap;
        if this_miss < other_miss {
            return true;
        }
        if this_miss > other_miss {
            return false;
        }
        if this_overlap > other_overlap {
            return true;
        }
        if this_overlap < other_overlap {
            return false;
        }
        self.median_top >= other.median_top
    }
}

/// ColPartition store: arena + ColPartition_LIST links (ELIST2) + CLIST cells (boxes, partners).
#[derive(Clone, Debug)]
pub struct Parts {
    pub v: Vec<ColPartition>,
    /// ColPartition_LIST (ELIST2) links; element id = partition id
    pub l: Links,
    /// BLOBNBOX_CLIST and ColPartition_CLIST cells
    pub cl: CLinks,
}

impl Default for Parts {
    fn default() -> Self {
        Parts::new()
    }
}

impl std::ops::Index<u32> for Parts {
    type Output = ColPartition;
    fn index(&self, i: u32) -> &ColPartition {
        &self.v[i as usize]
    }
}
impl std::ops::IndexMut<u32> for Parts {
    fn index_mut(&mut self, i: u32) -> &mut ColPartition {
        &mut self.v[i as usize]
    }
}

/// Box for the `SortByBoxLeft<ColPartition>` comparator
fn pbox(v: &[ColPartition], id: u32) -> TBox {
    v[id as usize].bounding_box
}

impl Parts {
    pub fn new() -> Parts {
        Parts {
            v: Vec::new(),
            l: Links::new(true),
            cl: CLinks::new(),
        }
    }
    pub fn new_list(&mut self) -> ListId {
        self.l.new_list()
    }
    pub fn new_clist(&mut self) -> ListId {
        self.cl.new_list()
    }

    /// `ColPartition(blob_type, vertical)`
    pub fn new_part(&mut self, blob_type: RegionType, vertical: ICoord) -> u32 {
        let boxes = self.cl.new_list();
        let upper_partners = self.cl.new_list();
        let lower_partners = self.cl.new_list();
        self.v.push(ColPartition {
            alive: true,
            left_margin: -i32::MAX,
            right_margin: i32::MAX,
            bounding_box: TBox::NULL,
            median_bottom: i32::MAX,
            median_top: -i32::MAX,
            median_height: 0,
            median_left: i32::MAX,
            median_right: -i32::MAX,
            median_width: 0,
            blob_type,
            flow: FlowType::None,
            good_blob_score: 0,
            good_width: false,
            good_column: false,
            left_key_tab: false,
            right_key_tab: false,
            left_key: 0,
            right_key: 0,
            type_: PolyType::Unknown,
            vertical,
            boxes,
            upper_partners,
            lower_partners,
            working_set: NIL,
            column_set: NIL,
            last_add_was_vertical: false,
            block_owned: false,
            desperately_merged: false,
            owns_blobs: true,
            first_column: -1,
            last_column: -1,
            side_step: 0,
            top_spacing: 0,
            bottom_spacing: 0,
            nearest_neighbor_above: NIL,
            nearest_neighbor_below: NIL,
            space_above: 0,
            space_below: 0,
            space_to_left: 0,
            space_to_right: 0,
            special_blobs_densities: [0.0; BSTT_COUNT],
            type_before_table: PolyType::Unknown,
            inside_table_column: false,
        });
        let id = self.l.add_elem();
        debug_assert_eq!(id as usize, self.v.len() - 1);
        id
    }

    pub fn boxes(&self, p: u32) -> Vec<u32> {
        self.cl.items(self.v[p as usize].boxes)
    }
    pub fn boxes_count(&self, p: u32) -> i32 {
        self.cl.length(self.v[p as usize].boxes)
    }
    pub fn is_empty(&self, p: u32) -> bool {
        self.cl.empty(self.v[p as usize].boxes)
    }
    pub fn is_singleton(&self, p: u32) -> bool {
        self.cl.singleton(self.v[p as usize].boxes)
    }
    pub fn partners(&self, p: u32, upper: bool) -> ListId {
        if upper {
            self.v[p as usize].upper_partners
        } else {
            self.v[p as usize].lower_partners
        }
    }
    pub fn partner_ids(&self, p: u32, upper: bool) -> Vec<u32> {
        self.cl.items(self.partners(p, upper))
    }
    pub fn set_owns_blobs(&mut self, p: u32, owns: bool) {
        assert!(self.is_empty(p));
        self.v[p as usize].owns_blobs = owns;
    }

    /// `~ColPartition`: removes from partners and kills the slot
    pub fn delete_part(&mut self, p: u32) {
        for q in self.partner_ids(p, true) {
            self.remove_partner(q, false, p);
        }
        for q in self.partner_ids(p, false) {
            self.remove_partner(q, true, p);
        }
        self.v[p as usize].alive = false;
    }

    /// `FakePartition(box, block_type, blob_type, flow)`: partition with a fake blob (the new blob is added to the Heap)
    pub fn fake_partition(
        &mut self,
        h: &mut super::blobbox::Heap,
        bx: TBox,
        block_type: PolyType,
        blob_type: RegionType,
        flow: FlowType,
    ) -> u32 {
        let part = self.new_part(blob_type, ICoord { x: 0, y: 1 });
        self.v[part as usize].type_ = block_type;
        self.v[part as usize].flow = flow;
        let cb = h.ols.fake_blob(bx);
        let c = h.add_cblob(cb);
        let b = h.new_bbox(c);
        self.add_box(&h.bb, part, b);
        self.v[part as usize].left_margin = bx.l;
        self.v[part as usize].right_margin = bx.r;
        self.set_blob_types(&mut h.bb, part);
        self.compute_limits(&h.bb, part);
        self.claim_boxes(&mut h.bb, part);
        part
    }

    /// `MakeBigPartition(box, big_part_list)`
    pub fn make_big_partition(
        &mut self,
        bb: &mut [BlobNBox],
        b: u32,
        big_part_list: Option<ListId>,
    ) -> u32 {
        bb[b as usize].owner = NIL;
        let single = self.new_part(RegionType::Unknown, ICoord { x: 0, y: 1 });
        self.v[single as usize].flow = FlowType::None;
        self.add_box(bb, single, b);
        self.compute_limits(bb, single);
        self.claim_boxes(bb, single);
        self.set_blob_types(bb, single);
        self.v[single as usize].block_owned = true;
        if let Some(l) = big_part_list {
            self.l.push_back(l, single);
        }
        single
    }

    /// `MakeLinePartition(blob_type, vertical, left, bottom, right, top)`
    pub fn make_line_partition(
        &mut self,
        blob_type: RegionType,
        vertical: ICoord,
        left: i32,
        bottom: i32,
        right: i32,
        top: i32,
    ) -> u32 {
        let p = self.new_part(blob_type, vertical);
        let c = &mut self.v[p as usize];
        c.bounding_box = TBox::new(left, bottom, right, top);
        c.median_bottom = bottom;
        c.median_top = top;
        c.median_height = top - bottom;
        c.median_left = left;
        c.median_right = right;
        c.median_width = right - left;
        c.left_key = c.box_left_key();
        c.right_key = c.box_right_key();
        p
    }

    /// `AddBox`
    pub fn add_box(&mut self, bb: &[BlobNBox], p: u32, b: u32) {
        let bx = bb[b as usize].bx;
        let boxes = self.v[p as usize].boxes;
        {
            let c = &mut self.v[p as usize];
            if self.cl.empty(boxes) {
                c.bounding_box = bx;
            } else {
                c.bounding_box.add(&bx);
            }
        }
        let bxf = |id: u32| bb[id as usize].bx;
        if self.v[p as usize].is_vertical_type() {
            if !self.v[p as usize].last_add_was_vertical {
                self.cl
                    .sort(boxes, |a, b| sort_by_box_bottom(&bxf(a), &bxf(b)));
                self.v[p as usize].last_add_was_vertical = true;
            }
            self.cl
                .add_sorted(boxes, |a, b| sort_by_box_bottom(&bxf(a), &bxf(b)), true, b);
        } else {
            if self.v[p as usize].last_add_was_vertical {
                self.cl
                    .sort(boxes, |a, b| sort_by_box_left(&bxf(a), &bxf(b)));
                self.v[p as usize].last_add_was_vertical = false;
            }
            self.cl
                .add_sorted(boxes, |a, b| sort_by_box_left(&bxf(a), &bxf(b)), true, b);
        }
        let c = &mut self.v[p as usize];
        if !c.left_key_tab {
            c.left_key = c.box_left_key();
        }
        if !c.right_key_tab {
            c.right_key = c.box_right_key();
        }
    }

    /// `RemoveBox`
    pub fn remove_box(&mut self, bb: &[BlobNBox], p: u32, b: u32) {
        let boxes = self.v[p as usize].boxes;
        let mut it = self.cl.it(boxes);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            if self.cl.it_data(&it) == b {
                self.cl.extract(&mut it);
                self.compute_limits(bb, p);
                return;
            }
            it.forward(&self.cl.l);
        }
    }

    /// `BiggestBox`
    pub fn biggest_box(&self, bb: &[BlobNBox], p: u32) -> u32 {
        let mut biggest = NIL;
        let vert = self.v[p as usize].is_vertical_type();
        for b in self.boxes(p) {
            let bx = bb[b as usize].bx;
            if vert {
                if biggest == NIL || bx.width() > bb[biggest as usize].bx.width() {
                    biggest = b;
                }
            } else if biggest == NIL || bx.height() > bb[biggest as usize].bx.height() {
                biggest = b;
            }
        }
        biggest
    }

    /// `BoundsWithoutBox`
    pub fn bounds_without_box(&self, bb: &[BlobNBox], p: u32, b: u32) -> TBox {
        let mut result = TBox::NULL;
        for x in self.boxes(p) {
            if x != b {
                result.add(&bb[x as usize].bx);
            }
        }
        result
    }

    /// `ClaimBoxes`
    pub fn claim_boxes(&self, bb: &mut [BlobNBox], p: u32) {
        for b in self.boxes(p) {
            let o = bb[b as usize].owner;
            if o == NIL {
                bb[b as usize].owner = p;
            } else {
                assert_eq!(o, p, "ClaimBoxes: different owner");
            }
        }
    }
    /// `DisownBoxes`
    pub fn disown_boxes(&self, bb: &mut [BlobNBox], p: u32) {
        for b in self.boxes(p) {
            assert!(bb[b as usize].owner == p || bb[b as usize].owner == NIL);
            bb[b as usize].owner = NIL;
        }
    }
    /// `DisownBoxesNoAssert`
    pub fn disown_boxes_no_assert(&self, bb: &mut [BlobNBox], p: u32) {
        for b in self.boxes(p) {
            if bb[b as usize].owner == p {
                bb[b as usize].owner = NIL;
            }
        }
    }

    /// `ReleaseNonLeaderBoxes`
    pub fn release_non_leader_boxes(&mut self, bb: &mut [BlobNBox], p: u32) -> bool {
        let boxes = self.v[p as usize].boxes;
        let mut it = self.cl.it(boxes);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            let b = self.cl.it_data(&it);
            if bb[b as usize].flow != FlowType::Leader {
                if bb[b as usize].owner == p {
                    bb[b as usize].owner = NIL;
                }
                self.cl.extract(&mut it);
            }
            it.forward(&self.cl.l);
        }
        if self.cl.empty(boxes) {
            return false;
        }
        self.v[p as usize].flow = FlowType::Leader;
        self.compute_limits(bb, p);
        true
    }

    /// `DeleteBoxes`: blobs are removed from the list (the blobs in the Heap are marked dead; ownership is dropped)
    pub fn delete_boxes(&mut self, bb: &mut [BlobNBox], p: u32) -> Vec<u32> {
        let boxes = self.v[p as usize].boxes;
        let ids = self.cl.items(boxes);
        self.cl.clear(boxes);
        for &b in &ids {
            bb[b as usize].owner = NIL;
        }
        ids
    }

    /// `ReflectInYAxis`
    pub fn reflect_in_y_axis(&mut self, bb: &[BlobNBox], p: u32) {
        let boxes = self.v[p as usize].boxes;
        let rev = self.cl.new_list();
        let mut rit = self.cl.it(rev);
        let mut it = self.cl.it(boxes);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            let d = self.cl.extract(&mut it);
            self.cl.add_before_then_move(&mut rit, d);
            it.forward(&self.cl.l);
        }
        it.add_list_after(&mut self.cl.l, rev);
        let c = &mut self.v[p as usize];
        assert!(!c.left_key_tab && !c.right_key_tab);
        let tmp = c.left_margin;
        c.left_margin = -c.right_margin;
        c.right_margin = -tmp;
        self.compute_limits(bb, p);
    }

    /// `IsLegal`
    pub fn is_legal(&self, p: u32) -> bool {
        let c = &self.v[p as usize];
        if c.bounding_box.l > c.bounding_box.r {
            return false;
        }
        if c.left_margin > c.bounding_box.l || c.right_margin < c.bounding_box.r {
            return false;
        }
        if c.left_key > c.box_left_key() || c.right_key < c.box_right_key() {
            return false;
        }
        true
    }

    /// `ConfirmNoTabViolation`
    pub fn confirm_no_tab_violation(&self, bb: &[BlobNBox], p: u32, o: u32) -> bool {
        let (a, b) = (
            &self.v[p as usize].bounding_box,
            &self.v[o as usize].bounding_box,
        );
        if a.r < b.l && a.r < self.left_blob_rule(bb, o) {
            return false;
        }
        if b.r < a.l && b.r < self.left_blob_rule(bb, p) {
            return false;
        }
        if a.l > b.r && a.l > self.right_blob_rule(bb, o) {
            return false;
        }
        if b.l > a.r && b.l > self.right_blob_rule(bb, p) {
            return false;
        }
        true
    }

    /// `MatchingStrokeWidth`
    pub fn matching_stroke_width(
        &self,
        bb: &[BlobNBox],
        p: u32,
        o: u32,
        fractional_tolerance: f64,
        constant_tolerance: f64,
    ) -> bool {
        let (a, b) = (self.boxes(p), self.boxes(o));
        let (mut m, mut n) = (0, 0);
        for (x, y) in a.iter().zip(b.iter()) {
            if bb[*x as usize].matching_stroke_width(
                &bb[*y as usize],
                fractional_tolerance,
                constant_tolerance,
            ) {
                m += 1;
            } else {
                n += 1;
            }
        }
        m > n
    }

    /// `OKDiacriticMerge`
    pub fn ok_diacritic_merge(&self, bb: &[BlobNBox], p: u32, candidate: u32) -> bool {
        let mut min_top = i32::MAX;
        let mut max_bottom = -i32::MAX;
        for b in self.boxes(p) {
            let blob = &bb[b as usize];
            if !blob.is_diacritic() {
                return false;
            }
            if blob.base_char_top < min_top {
                min_top = blob.base_char_top;
            }
            if blob.base_char_bottom > max_bottom {
                max_bottom = blob.base_char_bottom;
            }
        }
        let c = &self.v[candidate as usize];
        min_top > c.median_bottom && max_bottom < c.median_top
    }

    /// `LeftBlobRule`
    pub fn left_blob_rule(&self, bb: &[BlobNBox], p: u32) -> i32 {
        bb[self.cl.first_data(self.v[p as usize].boxes) as usize].left_rule
    }
    /// `RightBlobRule`
    pub fn right_blob_rule(&self, bb: &[BlobNBox], p: u32) -> i32 {
        bb[self.cl.last_data(self.v[p as usize].boxes) as usize].right_rule
    }

    /// `SpecialBlobsCount`
    pub fn special_blobs_count(
        &self,
        bb: &[BlobNBox],
        p: u32,
        t: super::blobbox::SpecialText,
    ) -> i32 {
        self.boxes(p)
            .iter()
            .filter(|&&b| bb[b as usize].spt_type == t)
            .count() as i32
    }
    /// `ComputeSpecialBlobsDensity`
    pub fn compute_special_blobs_density(&mut self, bb: &[BlobNBox], p: u32) {
        self.v[p as usize].special_blobs_densities = [0.0; BSTT_COUNT];
        let ids = self.boxes(p);
        if ids.is_empty() {
            return;
        }
        for &b in &ids {
            self.v[p as usize].special_blobs_densities[bb[b as usize].spt_type as usize] += 1.0;
        }
        let n = ids.len() as f32;
        for d in self.v[p as usize].special_blobs_densities.iter_mut() {
            *d /= n;
        }
    }

    /// `AddPartner`
    pub fn add_partner(&mut self, p: u32, upper: bool, partner: u32) {
        let v = &self.v;
        let cmp = |a: u32, b: u32| sort_by_box_left(&pbox(v, a), &pbox(v, b));
        let (pl, ml) = if upper {
            (
                v[partner as usize].lower_partners,
                v[p as usize].upper_partners,
            )
        } else {
            (
                v[partner as usize].upper_partners,
                v[p as usize].lower_partners,
            )
        };
        self.cl.add_sorted(pl, cmp, true, p);
        self.cl.add_sorted(ml, cmp, true, partner);
    }
    /// `RemovePartner`
    pub fn remove_partner(&mut self, p: u32, upper: bool, partner: u32) {
        let l = self.partners(p, upper);
        let mut it = self.cl.it(l);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            if self.cl.it_data(&it) == partner {
                self.cl.extract(&mut it);
                break;
            }
            it.forward(&self.cl.l);
        }
    }
    /// `SingletonPartner`
    pub fn singleton_partner(&self, p: u32, upper: bool) -> u32 {
        let l = self.partners(p, upper);
        if !self.cl.singleton(l) {
            return NIL;
        }
        self.cl.first_data(l)
    }

    /// `Absorb(other, cb)`: `other` is deleted.
    pub fn absorb(
        &mut self,
        bb: &mut [BlobNBox],
        p: u32,
        other: u32,
        cb: Option<&dyn Fn(i32) -> bool>,
    ) {
        assert_eq!(
            self.v[p as usize].owns_blobs,
            self.v[other as usize].owns_blobs
        );
        // special_blobs_densities_ (as in Tesseract: zeroed first)
        self.v[p as usize].special_blobs_densities = [0.0; BSTT_COUNT];
        let w1 = self.boxes_count(p) as u32;
        let w2 = self.boxes_count(other) as u32;
        for t in 0..BSTT_COUNT {
            let new_val = self.v[p as usize].special_blobs_densities[t] * w1 as f32
                + self.v[other as usize].special_blobs_densities[t] * w2 as f32;
            if w1 == 0 || w2 == 0 {
                assert!(w1 + w2 > 0);
                self.v[p as usize].special_blobs_densities[t] = new_val / (w1 + w2) as f32;
            }
        }
        // move the boxes
        let boxes = self.v[p as usize].boxes;
        let oboxes = self.v[other as usize].boxes;
        let mut it = self.cl.it(boxes);
        let mut it2 = self.cl.it(oboxes);
        while !it2.empty(&self.cl.l) {
            let b2 = self.cl.extract(&mut it2);
            let prev_owner = bb[b2 as usize].owner;
            if prev_owner != other && prev_owner != NIL {
                it2.forward(&self.cl.l);
                continue;
            }
            if prev_owner == other {
                bb[b2 as usize].owner = p;
            }
            self.cl.add_to_end_it(&mut it, b2);
            it2.forward(&self.cl.l);
        }
        {
            let (a, o) = if p < other {
                let (x, y) = self.v.split_at_mut(other as usize);
                (&mut x[p as usize], &y[0])
            } else {
                let (x, y) = self.v.split_at_mut(p as usize);
                (&mut y[0], &x[other as usize])
            };
            a.left_margin = a.left_margin.min(o.left_margin);
            a.right_margin = a.right_margin.max(o.right_margin);
            if o.left_key < a.left_key {
                a.left_key = o.left_key;
                a.left_key_tab = o.left_key_tab;
            }
            if o.right_key > a.right_key {
                a.right_key = o.right_key;
                a.right_key_tab = o.right_key_tab;
            }
            if !dominates_in_merge(a.flow, o.flow) {
                a.flow = o.flow;
                a.blob_type = o.blob_type;
            }
        }
        self.set_blob_types(bb, p);
        {
            let bxf = |id: u32| bb[id as usize].bx;
            if self.v[p as usize].is_vertical_type() {
                self.cl
                    .sort(boxes, |a, b| sort_by_box_bottom(&bxf(a), &bxf(b)));
                self.v[p as usize].last_add_was_vertical = true;
            } else {
                self.cl
                    .sort(boxes, |a, b| sort_by_box_left(&bxf(a), &bxf(b)));
                self.v[p as usize].last_add_was_vertical = false;
            }
        }
        self.compute_limits(bb, p);
        // inherit the partners
        for upper in [false, true] {
            let src = self.partners(other, upper);
            let partners = self.cl.items(src);
            self.cl.clear(src);
            for partner in partners {
                self.remove_partner(partner, !upper, other);
                self.remove_partner(partner, !upper, p);
                self.add_partner(partner, !upper, p);
            }
        }
        self.delete_part(other);
        if let Some(cb) = cb {
            self.set_column_goodness(p, cb);
        }
    }

    /// `OKMergeOverlap`
    pub fn ok_merge_overlap(&self, p: u32, m1: u32, m2: u32, ok_box_overlap: i32) -> bool {
        let (me, a, b) = (
            &self.v[p as usize],
            &self.v[m1 as usize],
            &self.v[m2 as usize],
        );
        if me.is_vertical_type() || a.is_vertical_type() || b.is_vertical_type() {
            return false;
        }
        if !a.v_significant_core_overlap(b) {
            return false;
        }
        let merged = a.bounding_box.union(&b.bounding_box);
        if merged.b < me.median_top
            && merged.t > me.median_bottom
            && merged.b < me.bounding_box.t - ok_box_overlap
            && merged.t > me.bounding_box.b + ok_box_overlap
        {
            return false;
        }
        true
    }

    /// `OverlapSplitBlob`
    pub fn overlap_split_blob(&self, bb: &[BlobNBox], p: u32, bx: &TBox) -> u32 {
        let ids = self.boxes(p);
        if ids.len() <= 1 {
            return NIL;
        }
        let mut left_box = bb[ids[0] as usize].bx;
        for &b in &ids[1..] {
            left_box.add(&bb[b as usize].bx);
            if left_box.overlap(bx) {
                return b;
            }
        }
        NIL
    }

    /// `ShallowCopy`
    pub fn shallow_copy(&mut self, p: u32) -> u32 {
        let (bt, vert) = (self.v[p as usize].blob_type, self.v[p as usize].vertical);
        let n = self.new_part(bt, vert);
        let s = self.v[p as usize].clone();
        let d = &mut self.v[n as usize];
        d.left_margin = s.left_margin;
        d.right_margin = s.right_margin;
        d.bounding_box = s.bounding_box;
        d.special_blobs_densities = s.special_blobs_densities;
        d.median_bottom = s.median_bottom;
        d.median_top = s.median_top;
        d.median_height = s.median_height;
        d.median_left = s.median_left;
        d.median_right = s.median_right;
        d.median_width = s.median_width;
        d.good_width = s.good_width;
        d.good_column = s.good_column;
        d.left_key_tab = s.left_key_tab;
        d.right_key_tab = s.right_key_tab;
        d.type_ = s.type_;
        d.flow = s.flow;
        d.left_key = s.left_key;
        d.right_key = s.right_key;
        d.first_column = s.first_column;
        d.last_column = s.last_column;
        d.owns_blobs = false;
        n
    }

    /// `CopyButDontOwnBlobs`
    pub fn copy_but_dont_own_blobs(&mut self, p: u32) -> u32 {
        let c = self.shallow_copy(p);
        self.set_owns_blobs(c, false);
        let cl = self.v[c as usize].boxes;
        let mut ins = self.cl.it(cl);
        for b in self.boxes(p) {
            self.cl.add_after_then_move(&mut ins, b);
        }
        c
    }

    /// `SplitAtBlob`
    pub fn split_at_blob(&mut self, bb: &mut [BlobNBox], p: u32, split_blob: u32) -> u32 {
        let sp = self.shallow_copy(p);
        let owns = self.v[p as usize].owns_blobs;
        self.set_owns_blobs(sp, owns);
        let boxes = self.v[p as usize].boxes;
        let mut it = self.cl.it(boxes);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            let b = self.cl.it_data(&it);
            let prev_owner = bb[b as usize].owner;
            assert!(!owns || prev_owner == p || prev_owner == NIL);
            if b == split_blob || !self.is_empty(sp) {
                let d = self.cl.extract(&mut it);
                self.add_box(bb, sp, d);
                if owns && prev_owner != NIL {
                    bb[b as usize].owner = sp;
                }
            }
            it.forward(&self.cl.l);
        }
        assert!(!self.cl.empty(boxes));
        if self.is_empty(sp) {
            self.delete_part(sp);
            return NIL;
        }
        self.v[p as usize].right_key_tab = false;
        self.v[sp as usize].left_key_tab = false;
        self.compute_limits(bb, p);
        self.compute_limits(bb, sp);
        sp
    }

    /// `SplitAt(split_x)`
    pub fn split_at(&mut self, bb: &mut [BlobNBox], p: u32, split_x: i32) -> u32 {
        let pb = self.v[p as usize].bounding_box;
        if split_x <= pb.l || split_x >= pb.r {
            return NIL;
        }
        let sp = self.shallow_copy(p);
        let owns = self.v[p as usize].owns_blobs;
        self.set_owns_blobs(sp, owns);
        let boxes = self.v[p as usize].boxes;
        let mut it = self.cl.it(boxes);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            let b = self.cl.it_data(&it);
            let prev_owner = bb[b as usize].owner;
            assert!(!owns || prev_owner == p || prev_owner == NIL);
            if bb[b as usize].bx.l >= split_x {
                let d = self.cl.extract(&mut it);
                self.add_box(bb, sp, d);
                if owns && prev_owner != NIL {
                    bb[b as usize].owner = sp;
                }
            }
            it.forward(&self.cl.l);
        }
        if self.cl.empty(boxes) {
            // If all blobs are on the right, revert
            let spb = self.v[sp as usize].boxes;
            it.add_list_after(&mut self.cl.l, spb);
        }
        assert!(!self.cl.empty(boxes));
        if self.is_empty(sp) {
            self.delete_part(sp);
            return NIL;
        }
        self.v[p as usize].right_key_tab = false;
        self.v[sp as usize].left_key_tab = false;
        self.v[p as usize].right_margin = split_x;
        self.v[sp as usize].left_margin = split_x;
        self.compute_limits(bb, p);
        self.compute_limits(bb, sp);
        sp
    }

    /// `ComputeLimits`
    pub fn compute_limits(&mut self, bb: &[BlobNBox], p: u32) {
        let ids = self.boxes(p);
        let mut non_leader_count = 0;
        {
            let c = &mut self.v[p as usize];
            c.bounding_box = TBox::NULL;
            if ids.is_empty() {
                c.bounding_box.set_left(c.left_margin);
                c.bounding_box.set_right(c.right_margin);
                c.bounding_box.set_bottom(0);
                c.bounding_box.set_top(0);
            } else {
                for &b in &ids {
                    c.bounding_box.add(&bb[b as usize].bx);
                    if bb[b as usize].flow != FlowType::Leader {
                        non_leader_count += 1;
                    }
                }
            }
            if !c.left_key_tab {
                c.left_key = c.box_left_key();
            }
            if !c.right_key_tab {
                c.right_key = c.box_right_key();
            }
        }
        if ids.is_empty() {
            return;
        }
        {
            let c = &mut self.v[p as usize];
            let bx = c.bounding_box;
            if c.is_image_type()
                || c.blob_type == RegionType::RectImage
                || c.blob_type == RegionType::PolyImage
            {
                c.median_top = bx.t;
                c.median_bottom = bx.b;
                c.median_height = bx.height();
                c.median_left = bx.l;
                c.median_right = bx.r;
                c.median_width = bx.width();
            } else {
                let mut top_stats = Stats::new(bx.b, bx.t);
                let mut bottom_stats = Stats::new(bx.b, bx.t);
                let mut height_stats = Stats::new(0, bx.height());
                let mut left_stats = Stats::new(bx.l, bx.r);
                let mut right_stats = Stats::new(bx.l, bx.r);
                let mut width_stats = Stats::new(0, bx.width());
                for &b in &ids {
                    let blob = &bb[b as usize];
                    if non_leader_count == 0 || blob.flow != FlowType::Leader {
                        let box_ = blob.bx;
                        let area = box_.area();
                        top_stats.add(box_.t, area);
                        bottom_stats.add(box_.b, area);
                        height_stats.add(box_.height(), area);
                        left_stats.add(box_.l, area);
                        right_stats.add(box_.r, area);
                        width_stats.add(box_.width(), area);
                    }
                }
                c.median_top = (top_stats.median() + 0.5) as i32;
                c.median_bottom = (bottom_stats.median() + 0.5) as i32;
                c.median_height = (height_stats.median() + 0.5) as i32;
                c.median_left = (left_stats.median() + 0.5) as i32;
                c.median_right = (right_stats.median() + 0.5) as i32;
                c.median_width = (width_stats.median() + 0.5) as i32;
            }
        }
        // re-sort the partner lists
        for upper in [false, true] {
            let l = self.partners(p, upper);
            let partners = self.cl.items(l);
            self.cl.clear(l);
            for partner in partners {
                self.remove_partner(partner, !upper, p);
                self.add_partner(partner, !upper, p);
            }
        }
    }

    /// `CountOverlappingBoxes`
    pub fn count_overlapping_boxes(&self, bb: &[BlobNBox], p: u32, bx: &TBox) -> i32 {
        self.boxes(p)
            .iter()
            .filter(|&&b| bx.overlap(&bb[b as usize].bx))
            .count() as i32
    }

    /// `SetColumnGoodness`
    pub fn set_column_goodness(&mut self, p: u32, cb: &dyn Fn(i32) -> bool) {
        let c = &mut self.v[p as usize];
        let y = c.mid_y();
        let width = c.right_at_y(y) - c.left_at_y(y);
        c.good_width = cb(width);
        c.good_column = c.blob_type == RegionType::Text && c.left_key_tab && c.right_key_tab;
    }

    /// `MarkAsLeaderIfMonospaced`
    pub fn mark_as_leader_if_monospaced(&mut self, bb: &mut [BlobNBox], p: u32) -> bool {
        let mut result = false;
        let pbx = self.v[p as usize].bounding_box;
        let mut part_width = pbx.width();
        let mut gap_stats = Stats::new(0, part_width - 1);
        let mut width_stats = Stats::new(0, part_width - 1);
        let ids = self.boxes(p);
        let mut prev = ids[0];
        bb[prev as usize].flow = FlowType::Neighbours;
        width_stats.add(bb[prev as usize].bx.width(), 1);
        let mut blob_count = 1;
        for &b in &ids[1..] {
            let (left, right) = (bb[b as usize].bx.l, bb[b as usize].bx.r);
            gap_stats.add(left - bb[prev as usize].bx.r, 1);
            width_stats.add(right - left, 1);
            bb[b as usize].flow = FlowType::Neighbours;
            prev = b;
            blob_count += 1;
        }
        let median_gap = gap_stats.median();
        let median_width = width_stats.median();
        let max_width = median_gap.max(median_width);
        let min_width = median_gap.min(median_width);
        let gap_iqr = gap_stats.ile(0.75) - gap_stats.ile(0.25);
        if gap_iqr < max_width * K_MAX_LEADER_GAP_FRACTION_OF_MAX
            && gap_iqr < min_width * K_MAX_LEADER_GAP_FRACTION_OF_MIN
            && blob_count >= K_MIN_LEADER_COUNT
        {
            let offset = (gap_iqr * 2.0).ceil() as i32;
            let mut min_step = (median_gap + median_width + 0.5) as i32;
            let max_step = min_step + offset;
            min_step -= offset;
            let part_left = pbx.l - min_step / 2;
            part_width += min_step;
            let mut projection = vec![DpPoint::default(); part_width.max(0) as usize];
            for &b in &ids {
                let bx = bb[b as usize].bx;
                // Tesseract bug preserved: appended to the same (left - part_left) point for every x
                for _x in bx.l..bx.r {
                    projection[(bx.l - part_left) as usize].local_cost += bx.height();
                }
            }
            let best_end = DpPoint::solve(min_step, max_step, &mut projection);
            if let Some(be) = best_end.filter(|&be| projection[be].total_cost < blob_count) {
                let _ = be;
                result = true;
                let mut modified = false;
                let boxes = self.v[p as usize].boxes;
                let mut it = self.cl.it(boxes);
                it.mark_cycle_pt();
                while !it.cycled_list(&self.cl.l) {
                    let b = self.cl.it_data(&it);
                    if it.at_first(&self.cl.l) {
                        let nb = self.cl.data[it.data_relative(&self.cl.l, 1) as usize];
                        let gap = bb[nb as usize].bx.l - bb[b as usize].bx.r;
                        if bb[b as usize].bx.width() + gap > max_step {
                            self.cl.extract(&mut it);
                            modified = true;
                            it.forward(&self.cl.l);
                            continue;
                        }
                    }
                    if it.at_last(&self.cl.l) {
                        let pb = self.cl.data[it.data_relative(&self.cl.l, -1) as usize];
                        let gap = bb[b as usize].bx.l - bb[pb as usize].bx.r;
                        if bb[b as usize].bx.width() + gap > max_step {
                            self.cl.extract(&mut it);
                            modified = true;
                            break;
                        }
                    }
                    bb[b as usize].region_type = RegionType::Text;
                    bb[b as usize].flow = FlowType::Leader;
                    it.forward(&self.cl.l);
                }
                if modified {
                    self.compute_limits(bb, p);
                }
                self.v[p as usize].blob_type = RegionType::Text;
                self.v[p as usize].flow = FlowType::Leader;
            }
        }
        result
    }

    /// `SetRegionAndFlowTypesFromProjectionValue`
    pub fn set_region_and_flow_types_from_projection_value(
        &mut self,
        bb: &mut [BlobNBox],
        p: u32,
        value: i32,
    ) {
        let mut blob_count = 0;
        let mut good_blob_score = 0;
        let mut noisy_count = 0;
        let mut hline_count = 0;
        let mut vline_count = 0;
        for b in self.boxes(p) {
            blob_count += 1;
            noisy_count += BlobNBox::noisy_neighbours(bb, b);
            good_blob_score += bb[b as usize].good_text_blob();
            if bb[b as usize].region_type == RegionType::HLine {
                hline_count += 1;
            }
            if bb[b as usize].region_type == RegionType::VLine {
                vline_count += 1;
            }
        }
        let _ = good_blob_score;
        {
            let c = &mut self.v[p as usize];
            c.flow = FlowType::Neighbours;
            c.blob_type = RegionType::Unknown;
            if hline_count > vline_count {
                c.flow = FlowType::None;
                c.blob_type = RegionType::HLine;
            } else if vline_count > hline_count {
                c.flow = FlowType::None;
                c.blob_type = RegionType::VLine;
            } else if !(-1..=1).contains(&value) {
                let (long_side, short_side);
                if value > 0 {
                    long_side = c.bounding_box.width();
                    short_side = c.bounding_box.height();
                    c.blob_type = RegionType::Text;
                } else {
                    long_side = c.bounding_box.height();
                    short_side = c.bounding_box.width();
                    c.blob_type = RegionType::VertText;
                }
                let mut strong_score = if blob_count >= K_HORZ_STRONG_TEXTLINE_COUNT {
                    1
                } else {
                    0
                };
                if short_side > K_HORZ_STRONG_TEXTLINE_HEIGHT {
                    strong_score += 1;
                }
                if short_side * K_HORZ_STRONG_TEXTLINE_ASPECT < long_side {
                    strong_score += 1;
                }
                if value.abs() >= K_MIN_STRONG_TEXT_VALUE {
                    c.flow = FlowType::StrongChain;
                } else if value.abs() >= K_MIN_CHAIN_TEXT_VALUE {
                    c.flow = FlowType::Chain;
                } else {
                    c.flow = FlowType::Neighbours;
                }
                if c.flow == FlowType::Chain && strong_score == 3 {
                    c.flow = FlowType::StrongChain;
                }
                if c.flow == FlowType::StrongChain && value < 0 && strong_score < 2 {
                    c.flow = FlowType::Chain;
                }
            }
            if c.flow == FlowType::Neighbours && noisy_count >= blob_count {
                c.flow = FlowType::NonText;
                c.blob_type = RegionType::Noise;
            }
        }
        self.set_blob_types(bb, p);
    }

    /// `SetBlobTypes`
    pub fn set_blob_types(&self, bb: &mut [BlobNBox], p: u32) {
        let c = &self.v[p as usize];
        if !c.owns_blobs {
            return;
        }
        for b in self.boxes(p) {
            let blob = &mut bb[b as usize];
            if blob.flow != FlowType::Leader {
                blob.flow = c.flow;
            }
            blob.region_type = c.blob_type;
            assert!(
                blob.owner == NIL || blob.owner == p,
                "SetBlobTypes: ownership"
            );
        }
    }

    /// `HasGoodBaseline`
    pub fn has_good_baseline(&self, bb: &[BlobNBox], p: u32) -> bool {
        let mut linepoints = DetLineFit::default();
        let mut total_height = 0;
        let mut coverage = 0;
        let mut height_count = 0;
        let ids = self.boxes(p);
        let n = ids.len();

        let mut bx = bb[ids[0] as usize].bx;
        let width = if self.v[p as usize].is_vertical_type() {
            let first_pt = ICoord { x: bx.r, y: bx.b };
            linepoints.add(first_pt);
            let mut i = 1;
            while i < n && i != n - 1 {
                bx = bb[ids[i] as usize].bx;
                linepoints.add(ICoord {
                    x: bx.r,
                    y: w16((bx.t + bx.b) / 2),
                });
                total_height += bx.width();
                coverage += bx.height();
                height_count += 1;
                i += 1;
            }
            let last = if n == 1 { ids[0] } else { ids[n - 1] };
            bx = bb[last as usize].bx;
            let last_pt = ICoord { x: bx.r, y: bx.t };
            linepoints.add(last_pt);
            last_pt.y - first_pt.y
        } else {
            let first_pt = ICoord { x: bx.l, y: bx.b };
            linepoints.add(first_pt);
            let mut i = 1;
            while i < n && i != n - 1 {
                bx = bb[ids[i] as usize].bx;
                linepoints.add(ICoord {
                    x: w16((bx.l + bx.r) / 2),
                    y: bx.b,
                });
                total_height += bx.height();
                coverage += bx.width();
                height_count += 1;
                i += 1;
            }
            let last = if n == 1 { ids[0] } else { ids[n - 1] };
            bx = bb[last as usize].bx;
            let last_pt = ICoord { x: bx.r, y: bx.b };
            linepoints.add(last_pt);
            last_pt.x - first_pt.x
        };
        if height_count == 0 {
            return false;
        }
        let max_error = K_MAX_BASELINE_ERROR * total_height as f64 / height_count as f64;
        let (error, _, _) = linepoints.fit();
        error < max_error && coverage as f64 >= K_MIN_BASELINE_COVERAGE * width as f64
    }

    /// `SmoothPartnerRun`
    pub fn smooth_partner_run(&mut self, p: u32, working_set_count: i32) {
        let mut left_stats = Stats::new(0, working_set_count - 1);
        let mut right_stats = Stats::new(0, working_set_count - 1);
        let mut max_type = self.v[p as usize].type_;
        let mut partner = self.singleton_partner(p, false);
        while partner != NIL {
            let pc = &self.v[partner as usize];
            if pc.type_ > max_type {
                max_type = pc.type_;
            }
            if self.v[p as usize].column_set == pc.column_set {
                left_stats.add(pc.first_column, 1);
                right_stats.add(pc.last_column, 1);
            }
            partner = self.singleton_partner(partner, false);
        }
        self.v[p as usize].type_ = max_type;
        let mut partner = self.singleton_partner(p, false);
        while partner != NIL {
            self.v[partner as usize].type_ = max_type;
            partner = self.singleton_partner(partner, false);
        }
    }

    /// `RefinePartnersByType`
    pub fn refine_partners_by_type(&mut self, p: u32, upper: bool) {
        let l = self.partners(p, upper);
        let c = &self.v[p as usize];
        let image_like = c.is_image_type() || c.is_line_type() || c.type_ == PolyType::Table;
        let mut it = self.cl.it(l);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            let partner = self.cl.it_data(&it);
            let remove = if !image_like {
                !ColPartition::types_similar(
                    self.v[p as usize].type_,
                    self.v[partner as usize].type_,
                )
            } else {
                self.v[partner as usize].blob_type != RegionType::PolyImage
                    || self.v[p as usize].blob_type != RegionType::PolyImage
            };
            if remove {
                self.remove_partner(partner, !upper, p);
                self.cl.extract(&mut it);
            }
            it.forward(&self.cl.l);
        }
    }

    /// `RefinePartnerShortcuts`
    pub fn refine_partner_shortcuts(&mut self, p: u32, upper: bool) {
        let l = self.partners(p, upper);
        loop {
            let mut done_any = false;
            let mut it = self.cl.it(l);
            it.mark_cycle_pt();
            while !it.cycled_list(&self.cl.l) {
                let a = self.cl.it_data(&it);
                let al = self.partners(a, upper);
                let mut it1 = self.cl.it(al);
                it1.mark_cycle_pt();
                while !it1.cycled_list(&self.cl.l) {
                    let b1 = self.cl.it_data(&it1);
                    if b1 == p {
                        done_any = true;
                        self.cl.extract(&mut it);
                        self.remove_partner(a, !upper, p);
                        break;
                    }
                    let mut it2 = self.cl.it(l);
                    it2.mark_cycle_pt();
                    while !it2.cycled_list(&self.cl.l) {
                        let b2 = self.cl.it_data(&it2);
                        if b1 == b2 {
                            self.cl.extract(&mut it2);
                            self.remove_partner(b2, !upper, p);
                            done_any = true;
                            break;
                        }
                        it2.forward(&self.cl.l);
                    }
                    if done_any {
                        break;
                    }
                    it1.forward(&self.cl.l);
                }
                if done_any {
                    break;
                }
                it.forward(&self.cl.l);
            }
            if !(done_any && !self.cl.empty(l) && !self.cl.singleton(l)) {
                break;
            }
        }
    }

    /// `RefinePartnersByOverlap`
    pub fn refine_partners_by_overlap(&mut self, p: u32, upper: bool) {
        let l = self.partners(p, upper);
        let ids = self.cl.items(l);
        let mut best_partner = ids[0];
        let mut best_overlap = 0;
        let pb = self.v[p as usize].bounding_box;
        for &q in &ids {
            let qb = self.v[q as usize].bounding_box;
            let overlap = pb.r.min(qb.r) - pb.l.max(qb.l);
            if overlap > best_overlap {
                best_overlap = overlap;
                best_partner = q;
            }
        }
        let mut it = self.cl.it(l);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.cl.l) {
            let q = self.cl.it_data(&it);
            if q != best_partner {
                self.remove_partner(q, !upper, p);
                self.cl.extract(&mut it);
            }
            it.forward(&self.cl.l);
        }
    }

    // ------------------------------------------------------------ ColPartition_LIST helpers
    pub fn list_ids(&self, l: ListId) -> Vec<u32> {
        self.l.ids(l)
    }
    pub fn list_push(&mut self, l: ListId, p: u32) {
        self.l.push_back(l, p);
    }
    pub fn list_sort(&mut self, l: ListId, cmp: impl Fn(&ColPartition, &ColPartition) -> i32) {
        let v = &self.v;
        self.l.sort(l, |a, b| cmp(&v[a as usize], &v[b as usize]));
    }
    pub fn it(&self, l: ListId) -> EIt {
        EIt::new(&self.l, l)
    }
}

// ------------------------------------------------------------------ LineSpacingBlocks helpers
const PN_ABOVE2: usize = 0;
const PN_ABOVE1: usize = 1;
const PN_UPPER: usize = 2;
const PN_LOWER: usize = 3;
const PN_BELOW1: usize = 4;
const PN_BELOW2: usize = 5;
const PN_COUNT: usize = 6;

/// `MedianSpacing(page_height, it)`: from the iterator's position to the end of the loop
fn median_spacing(ps: &Parts, page_height: i32, it: &EIt) -> i32 {
    let mut it = *it;
    let mut stats = Stats::new(0, page_height - 1);
    while !it.cycled_list(&ps.l) {
        let p = it.data();
        it.forward(&ps.l);
        stats.add(ps.v[p as usize].bottom_spacing, 1);
        stats.add(ps.v[p as usize].top_spacing, 1);
    }
    (stats.median() + 0.5) as i32
}

/// `OKSpacingBlip(resolution, median_spacing, parts + offset)`
fn ok_spacing_blip(
    ps: &Parts,
    resolution: i32,
    median: i32,
    n: &[u32; PN_COUNT],
    offset: i32,
) -> bool {
    let at = |i: usize| n[(i as i32 + offset) as usize];
    let (up, lo) = (at(PN_UPPER), at(PN_LOWER));
    ps.v[up as usize].summed_spacing_ok(&ps.v[lo as usize], median, resolution)
        && ((at(PN_ABOVE1) != NIL
            && ps.v[at(PN_ABOVE1) as usize].spacing_equal(median, resolution))
            || (at(PN_BELOW1) != NIL
                && ps.v[at(PN_BELOW1) as usize].spacing_equal(median, resolution)))
}

impl Parts {
    /// `SmoothSpacings(resolution, page_height, parts)`
    pub fn smooth_spacings(&mut self, resolution: i32, page_height: i32, parts: ListId) {
        let mut n = [NIL; PN_COUNT];
        let mut it = self.it(parts);
        it.mark_cycle_pt();
        let mut median_space = median_spacing(self, page_height, &it);
        let mut start_it = it;
        let mut end_it = it;
        for (i, slot) in n.iter_mut().enumerate() {
            if i < PN_UPPER || it.cycled_list(&self.l) {
                *slot = NIL;
            } else {
                if i == PN_LOWER {
                    end_it = it;
                }
                *slot = it.data();
                it.forward(&self.l);
            }
        }
        while n[PN_UPPER] != NIL {
            let cond = n[PN_LOWER] == NIL || {
                let (up, lo) = (&self.v[n[PN_UPPER] as usize], &self.v[n[PN_LOWER] as usize]);
                !up.spacings_equal(lo, resolution)
                    && !ok_spacing_blip(self, resolution, median_space, &n, 0)
                    && (n[PN_UPPER - 1] == NIL
                        || n[PN_LOWER - 1] == NIL
                        || !ok_spacing_blip(self, resolution, median_space, &n, -1)
                        || !lo.spacing_equal(median_space, resolution))
                    && (n[PN_UPPER + 1] == NIL
                        || n[PN_LOWER + 1] == NIL
                        || !ok_spacing_blip(self, resolution, median_space, &n, 1)
                        || !up.spacing_equal(median_space, resolution))
            };
            if cond {
                let mut sum_it = start_it;
                let last_part = n[PN_UPPER];
                let mut total_bottom = 0.0f64;
                let mut total_top = 0.0f64;
                let mut total_count = 0;
                let mut upper = sum_it.data();
                while upper != last_part {
                    total_bottom += self.v[upper as usize].bottom_spacing as f64;
                    total_top += self.v[upper as usize].top_spacing as f64;
                    total_count += 1;
                    sum_it.forward(&self.l);
                    upper = sum_it.data();
                }
                if total_count > 0 {
                    let top_spacing = (total_top / total_count as f64 + 0.5) as i32;
                    let bottom_spacing = (total_bottom / total_count as f64 + 0.5) as i32;
                    sum_it = start_it;
                    upper = sum_it.data();
                    while upper != last_part {
                        self.v[upper as usize].top_spacing = top_spacing;
                        self.v[upper as usize].bottom_spacing = bottom_spacing;
                        sum_it.forward(&self.l);
                        upper = sum_it.data();
                    }
                }
                start_it = end_it;
                median_space = median_spacing(self, page_height, &end_it);
            }
            for j in 1..PN_COUNT {
                n[j - 1] = n[j];
            }
            if it.cycled_list(&self.l) {
                n[PN_COUNT - 1] = NIL;
            } else {
                n[PN_COUNT - 1] = it.data();
                it.forward(&self.l);
            }
            end_it.forward(&self.l);
        }
    }
}

/// `UpdateLeftMargin`
fn update_left_margin(part: &ColPartition, margin_left: &mut i32, margin_right: &mut i32) -> bool {
    let pb = part.bounding_box;
    let (top, bottom) = (pb.t, pb.b);
    let tl_key = part.sort_key(part.left_margin, top);
    let tr_key = part.sort_key(pb.l, top);
    let bl_key = part.sort_key(part.left_margin, bottom);
    let br_key = part.sort_key(pb.l, bottom);
    let left_key = tl_key.max(bl_key);
    let right_key = tr_key.min(br_key);
    if left_key <= *margin_right && right_key >= *margin_left {
        *margin_right = (*margin_right).min(right_key);
        *margin_left = (*margin_left).max(left_key);
        return true;
    }
    false
}

/// `UpdateRightMargin`
fn update_right_margin(part: &ColPartition, margin_left: &mut i32, margin_right: &mut i32) -> bool {
    let pb = part.bounding_box;
    let (top, bottom) = (pb.t, pb.b);
    let tl_key = part.sort_key(pb.r, top);
    let tr_key = part.sort_key(part.right_margin, top);
    let bl_key = part.sort_key(pb.r, bottom);
    let br_key = part.sort_key(part.right_margin, bottom);
    let left_key = tl_key.max(bl_key);
    let right_key = tr_key.min(br_key);
    if left_key <= *margin_right && right_key >= *margin_left {
        *margin_right = (*margin_right).min(right_key);
        *margin_left = (*margin_left).max(left_key);
        return true;
    }
    false
}

impl Parts {
    /// `LeftEdgeRun(part_it, start, end)`
    pub fn left_edge_run(&self, part_it: &mut EIt) -> (ICoord, ICoord) {
        let v = &self.v;
        let s = &self.l;
        let mut part = part_it.data();
        let start_part = part;
        let mut start_y = v[part as usize].bounding_box.t;
        if !part_it.at_first(s) {
            let prev_bottom = v[part_it.data_relative(s, -1) as usize].bounding_box.b;
            if prev_bottom < start_y {
                start_y = prev_bottom;
            } else if prev_bottom > start_y {
                start_y = (start_y + prev_bottom) / 2;
            }
        }
        let mut margin_right = i32::MAX;
        let mut margin_left = -i32::MAX;
        update_left_margin(&v[part as usize], &mut margin_left, &mut margin_right);
        loop {
            part_it.forward(s);
            part = part_it.data();
            if !(!part_it.at_first(s)
                && update_left_margin(&v[part as usize], &mut margin_left, &mut margin_right))
            {
                break;
            }
        }
        let mut next_margin_right = i32::MAX;
        let mut next_margin_left = -i32::MAX;
        update_left_margin(
            &v[part as usize],
            &mut next_margin_left,
            &mut next_margin_right,
        );
        if next_margin_left > margin_right {
            let mut next_it = *part_it;
            loop {
                next_it.forward(s);
                part = next_it.data();
                if !(!next_it.at_first(s)
                    && update_left_margin(
                        &v[part as usize],
                        &mut next_margin_left,
                        &mut next_margin_right,
                    ))
                {
                    break;
                }
            }
            loop {
                part_it.backward(s);
                part = part_it.data();
                if !(part != start_part
                    && update_left_margin(
                        &v[part as usize],
                        &mut next_margin_left,
                        &mut next_margin_right,
                    ))
                {
                    break;
                }
            }
            part_it.forward(s);
        }
        let part = part_it.data_relative(s, -1);
        let pc = &v[part as usize];
        let mut end_y = pc.bounding_box.b;
        if !part_it.at_first(s) && v[part_it.data() as usize].bounding_box.t < end_y {
            end_y = (end_y + v[part_it.data() as usize].bounding_box.t) / 2;
        }
        let start = ICoord {
            x: w16(pc.x_at_y(margin_right, start_y)),
            y: w16(start_y),
        };
        let end = ICoord {
            x: w16(pc.x_at_y(margin_right, end_y)),
            y: w16(end_y),
        };
        (start, end)
    }

    /// `RightEdgeRun(part_it, start, end)`
    pub fn right_edge_run(&self, part_it: &mut EIt) -> (ICoord, ICoord) {
        let v = &self.v;
        let s = &self.l;
        let mut part = part_it.data();
        let start_part = part;
        let mut start_y = v[part as usize].bounding_box.b;
        if !part_it.at_last(s) {
            let next_y = v[part_it.data_relative(s, 1) as usize].bounding_box.t;
            if next_y > start_y {
                start_y = next_y;
            } else if next_y < start_y {
                start_y = (start_y + next_y) / 2;
            }
        }
        let mut margin_right = i32::MAX;
        let mut margin_left = -i32::MAX;
        update_right_margin(&v[part as usize], &mut margin_left, &mut margin_right);
        loop {
            part_it.backward(s);
            part = part_it.data();
            if !(!part_it.at_last(s)
                && update_right_margin(&v[part as usize], &mut margin_left, &mut margin_right))
            {
                break;
            }
        }
        let mut next_margin_right = i32::MAX;
        let mut next_margin_left = -i32::MAX;
        update_right_margin(
            &v[part as usize],
            &mut next_margin_left,
            &mut next_margin_right,
        );
        if next_margin_right < margin_left {
            let mut next_it = *part_it;
            loop {
                next_it.backward(s);
                part = next_it.data();
                if !(!next_it.at_last(s)
                    && update_right_margin(
                        &v[part as usize],
                        &mut next_margin_left,
                        &mut next_margin_right,
                    ))
                {
                    break;
                }
            }
            loop {
                part_it.forward(s);
                part = part_it.data();
                if !(part != start_part
                    && update_right_margin(
                        &v[part as usize],
                        &mut next_margin_left,
                        &mut next_margin_right,
                    ))
                {
                    break;
                }
            }
            part_it.backward(s);
        }
        let part = part_it.data_relative(s, 1);
        let pc = &v[part as usize];
        let mut end_y = pc.bounding_box.t;
        if !part_it.at_last(s) && v[part_it.data() as usize].bounding_box.b > end_y {
            end_y = (end_y + v[part_it.data() as usize].bounding_box.b) / 2;
        }
        let start = ICoord {
            x: w16(pc.x_at_y(margin_left, start_y)),
            y: w16(start_y),
        };
        let end = ICoord {
            x: w16(pc.x_at_y(margin_left, end_y)),
            y: w16(end_y),
        };
        (start, end)
    }
}
