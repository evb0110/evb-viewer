// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/tabfind.cpp
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Port of tabfind.cpp: TabFind (a blob grid that finds and holds tab-stop vectors).
//!
//! The `TabFind : AlignedBlob : BlobGrid` inheritance from C++ is built with composition: `ab.grid` blob grid,
//! `tvs` the TabVector store, `vectors` / `dead_vectors` lists and the persistent `v_it` iterator
//! (the start position of RightTabForBox/LeftTabForBox searches; preserved as in C++).
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::alignedblob::{AlignedBlob, AlignedBlobParams};
use super::bbgrid::{BBGrid, GridSearch, sort_by_box_left, sort_right_to_left};
use super::blobbox::{BlobNBox, FlowType, Heap, RegionType, TabType};
use super::colpart::{
    K_COLUMN_WIDTH_FACTOR, Parts, different_sizes, nearly_equal, unmergeable_type,
};
use super::colpartgrid::PartGrid;
use super::elist::{EIt, ListId, NIL};
use super::geom::{FCoord, ICoord, Stats, TBox};
use super::linefind::set_with_shrink;
use super::tabvector::{TabAlignment, TabFinder, TabVector, TabVectors};

const K_TAB_RADIUS_FACTOR: i32 = 5;
const K_MIN_VERTICAL_SEARCH: i32 = 3;
const K_MAX_VERTICAL_SEARCH: i32 = 12;
const K_MAX_RAGGED_SEARCH: i32 = 25;
const K_MIN_LINES_IN_COLUMN: i32 = 10;
const K_MIN_COLUMN_WIDTH: i32 = 200;
const K_MIN_FRACTIONAL_LINES_IN_COLUMN: f64 = 0.125;
const K_ALIGNED_FRACTION: f64 = 0.03125;
const K_MAX_GUTTER_WIDTH_ABSOLUTE: f64 = 2.00;
const K_RAGGED_GUTTER_MULTIPLE: i32 = 5;
const K_LINE_FRAGMENT_ASPECT_RATIO: f64 = 10.0;
const K_MIN_EVALUATED_TABS: i32 = 3;
const K_COS_MAX_SKEW_ANGLE: f64 = 0.866025;

/// Vector list view: Left/RightTabForBox (with the persistent iterator).
pub struct TabView<'a> {
    pub tvs: &'a TabVectors,
    pub v_it: &'a mut EIt,
    pub vertical_skew: ICoord,
    pub bleft: ICoord,
    pub tright: ICoord,
}

impl TabView<'_> {
    /// `SetupTabSearch`
    fn setup_tab_search(&self, x: i32, y: i32) -> (i32, i32) {
        let key1 = TabVector::sort_key_of(self.vertical_skew, x, (y + self.tright.y) / 2);
        let key2 = TabVector::sort_key_of(self.vertical_skew, x, (y + self.bleft.y) / 2);
        (key1.min(key2), key1.max(key2))
    }
    /// `RightTabForBox`
    pub fn right_tab_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> u32 {
        let l = &self.tvs.l;
        if self.v_it.empty(l) {
            return NIL;
        }
        let (top_y, bottom_y) = (bx.t, bx.b);
        let mid_y = (top_y + bottom_y) / 2;
        let right = if crossing { (bx.l + bx.r) / 2 } else { bx.r };
        let (min_key, max_key) = self.setup_tab_search(right, mid_y);
        let v = &self.tvs.v;
        while !self.v_it.at_first(l) && v[self.v_it.data() as usize].sort_key >= min_key {
            self.v_it.backward(l);
        }
        while !self.v_it.at_last(l) && v[self.v_it.data() as usize].sort_key < min_key {
            self.v_it.forward(l);
        }
        let mut best_v = NIL;
        let mut best_x = -1;
        let mut key_limit = -1;
        loop {
            let id = self.v_it.data();
            let tv = &v[id as usize];
            let x = tv.x_at_y(mid_y);
            if x >= right
                && (tv.v_overlap_y(top_y, bottom_y) > 0
                    || (extended && tv.extended_overlap(top_y, bottom_y) > 0))
                && (best_v == NIL || x < best_x)
            {
                best_v = id;
                best_x = x;
                key_limit = tv.sort_key + max_key - min_key;
            }
            if self.v_it.at_last(l) || (best_v != NIL && tv.sort_key > key_limit) {
                break;
            }
            self.v_it.forward(l);
            if self.v_it.at_first(l) {
                break;
            }
        }
        best_v
    }
    /// `LeftTabForBox`
    pub fn left_tab_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> u32 {
        let l = &self.tvs.l;
        if self.v_it.empty(l) {
            return NIL;
        }
        let (top_y, bottom_y) = (bx.t, bx.b);
        let mid_y = (top_y + bottom_y) / 2;
        let left = if crossing { (bx.l + bx.r) / 2 } else { bx.l };
        let (min_key, max_key) = self.setup_tab_search(left, mid_y);
        let v = &self.tvs.v;
        while !self.v_it.at_last(l) && v[self.v_it.data() as usize].sort_key <= max_key {
            self.v_it.forward(l);
        }
        while !self.v_it.at_first(l) && v[self.v_it.data() as usize].sort_key > max_key {
            self.v_it.backward(l);
        }
        let mut best_v = NIL;
        let mut best_x = -1;
        let mut key_limit = -1;
        loop {
            let id = self.v_it.data();
            let tv = &v[id as usize];
            let x = tv.x_at_y(mid_y);
            if x <= left
                && (tv.v_overlap_y(top_y, bottom_y) > 0
                    || (extended && tv.extended_overlap(top_y, bottom_y) > 0))
                && (best_v == NIL || x > best_x)
            {
                best_v = id;
                best_x = x;
                key_limit = tv.sort_key - (max_key - min_key);
            }
            if self.v_it.at_first(l) || (best_v != NIL && tv.sort_key < key_limit) {
                break;
            }
            self.v_it.backward(l);
            if self.v_it.at_last(l) {
                break;
            }
        }
        best_v
    }
    /// `RightEdgeForBox`
    pub fn right_edge_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> i32 {
        let v = self.right_tab_for_box(bx, crossing, extended);
        if v == NIL {
            self.tright.x
        } else {
            self.tvs.v[v as usize].x_at_y((bx.t + bx.b) / 2)
        }
    }
    /// `LeftEdgeForBox`
    pub fn left_edge_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> i32 {
        let v = self.left_tab_for_box(bx, crossing, extended);
        if v == NIL {
            self.bleft.x
        } else {
            self.tvs.v[v as usize].x_at_y((bx.t + bx.b) / 2)
        }
    }
}

/// `TabFind::AdjacentBlob`
fn adjacent_blob(
    grid: &BBGrid,
    bb: &[BlobNBox],
    bbox: u32,
    look_left: bool,
    ignore_images: bool,
    min_overlap_fraction: f64,
    gap_limit: i32,
    top_y: i32,
    bottom_y: i32,
) -> u32 {
    let bxf = |i: u32| bb[i as usize].bx;
    let mut ss = GridSearch::new();
    let bx = bb[bbox as usize].bx;
    let (left, right) = (bx.l, bx.r);
    let mid_x = (left + right) / 2;
    ss.start_side_search(grid, mid_x, bottom_y, top_y);
    let _ = bxf;
    let mut best_gap = 0;
    let mut result = NIL;
    loop {
        let neighbour = ss.next_side_search(grid, look_left);
        if neighbour == NIL {
            break;
        }
        if neighbour == bbox
            || (ignore_images && bb[neighbour as usize].region_type < RegionType::Unknown)
        {
            continue;
        }
        let nbox = bb[neighbour as usize].bx;
        let (n_top_y, n_bottom_y) = (nbox.t, nbox.b);
        let v_overlap = n_top_y.min(top_y) - n_bottom_y.max(bottom_y);
        let height = top_y - bottom_y;
        let n_height = n_top_y - n_bottom_y;
        if v_overlap as f64 > min_overlap_fraction * height.min(n_height) as f64
            && (min_overlap_fraction == 0.0 || !different_sizes(height, n_height))
        {
            let (n_left, n_right) = (nbox.l, nbox.r);
            let h_gap = n_left.max(left) - n_right.min(right);
            let n_mid_x = (n_left + n_right) / 2;
            if look_left == (n_mid_x < mid_x) && n_mid_x != mid_x {
                if h_gap > gap_limit {
                    return result;
                }
                let tt = if look_left {
                    bb[neighbour as usize].right_tab_type
                } else {
                    bb[neighbour as usize].left_tab_type
                };
                if h_gap > 0 && tt >= TabType::Confirmed {
                    return result;
                }
                if result == NIL || h_gap < best_gap {
                    result = neighbour;
                    best_gap = h_gap;
                } else {
                    return result;
                }
            }
        }
    }
    result
}

/// TabFind callbacks during Evaluate (blob grid + persistent iterator)
struct Finder<'a> {
    grid: &'a BBGrid,
    bb: &'a [BlobNBox],
    v_it: &'a mut EIt,
    vertical_skew: ICoord,
    bleft: ICoord,
    tright: ICoord,
}

impl TabFinder for Finder<'_> {
    /// `GutterWidthAndNeighbourGap`
    fn gutter_width_and_neighbour_gap(
        &mut self,
        tvs: &TabVectors,
        tab_x: i32,
        max_gutter: i32,
        left: bool,
        bbox: u32,
    ) -> (i32, i32) {
        let bb = self.bb;
        let bx = bb[bbox as usize].bx;
        let gutter_x = if left { bx.l } else { bx.r };
        let internal_x = if left { bx.r } else { bx.l };
        let tab_gap = if left {
            gutter_x - tab_x
        } else {
            tab_x - gutter_x
        };
        let mut gutter_width = max_gutter;
        if tab_gap > 0 {
            gutter_width += tab_gap;
        }
        let toi = bb[bbox as usize].flow == FlowType::TextOnImage;
        let gutter_bbox = adjacent_blob(
            self.grid,
            bb,
            bbox,
            left,
            toi,
            0.0,
            gutter_width,
            bx.t,
            bx.b,
        );
        if gutter_bbox != NIL {
            let gb = bb[gutter_bbox as usize].bx;
            gutter_width = if left { tab_x - gb.r } else { gb.l - tab_x };
        }
        let mut view = TabView {
            tvs,
            v_it: self.v_it,
            vertical_skew: self.vertical_skew,
            bleft: self.bleft,
            tright: self.tright,
        };
        if gutter_width >= max_gutter {
            let mut gutter_box = bx;
            if left {
                gutter_box.set_left(tab_x - max_gutter - 1);
                gutter_box.set_right(tab_x - max_gutter);
                let tab_gutter = view.right_edge_for_box(&gutter_box, true, false);
                if tab_gutter < tab_x - 1 {
                    gutter_width = tab_x - tab_gutter;
                }
            } else {
                gutter_box.set_left(tab_x + max_gutter);
                gutter_box.set_right(tab_x + max_gutter + 1);
                let tab_gutter = view.left_edge_for_box(&gutter_box, true, false);
                if tab_gutter > tab_x + 1 {
                    gutter_width = tab_gutter - tab_x;
                }
            }
        }
        if gutter_width > max_gutter {
            gutter_width = max_gutter;
        }
        let neighbour = adjacent_blob(
            self.grid,
            bb,
            bbox,
            !left,
            toi,
            0.0,
            gutter_width,
            bx.t,
            bx.b,
        );
        let mut neighbour_edge = if left {
            view.right_edge_for_box(&bx, true, false)
        } else {
            view.left_edge_for_box(&bx, true, false)
        };
        if neighbour != NIL {
            let n_box = bb[neighbour as usize].bx;
            if left && n_box.l < neighbour_edge {
                neighbour_edge = n_box.l;
            } else if !left && n_box.r > neighbour_edge {
                neighbour_edge = n_box.r;
            }
        }
        let neighbour_gap = if left {
            neighbour_edge - internal_x
        } else {
            internal_x - neighbour_edge
        };
        (gutter_width, neighbour_gap)
    }
    /// `GutterWidth`
    fn gutter_width(
        &mut self,
        _tvs: &TabVectors,
        bottom_y: i32,
        top_y: i32,
        v: &TabVector,
        ignore_unmergeables: bool,
        max_gutter_width: i32,
    ) -> (i32, i32) {
        gutter_width(
            self.grid,
            self.bb,
            bottom_y,
            top_y,
            v,
            ignore_unmergeables,
            max_gutter_width,
        )
    }
}

/// `TabFind::GutterWidth` -> (gutter, required_shift)
fn gutter_width(
    grid: &BBGrid,
    bb: &[BlobNBox],
    bottom_y: i32,
    top_y: i32,
    v: &TabVector,
    ignore_unmergeables: bool,
    max_gutter_width: i32,
) -> (i32, i32) {
    let right_to_left = v.is_left_tab();
    let bottom_x = v.x_at_y(bottom_y);
    let top_x = v.x_at_y(top_y);
    let start_x = if right_to_left {
        top_x.max(bottom_x)
    } else {
        top_x.min(bottom_x)
    };
    let mut ss = GridSearch::new();
    ss.start_side_search(grid, start_x, bottom_y, top_y);
    let mut min_gap = max_gutter_width;
    let mut required_shift = 0;
    loop {
        let blob = ss.next_side_search(grid, right_to_left);
        if blob == NIL {
            break;
        }
        let bx = bb[blob as usize].bx;
        if bx.b >= top_y || bx.t <= bottom_y {
            continue;
        }
        if bx.height() >= grid.gridsize() * 2
            && bx.height() as f64 > bx.width() as f64 * K_LINE_FRAGMENT_ASPECT_RATIO
        {
            continue;
        }
        if ignore_unmergeables && unmergeable_type(bb[blob as usize].region_type) {
            continue;
        }
        let mid_y = (bx.b + bx.t) / 2;
        let tab_x = v.x_at_y(mid_y);
        let gap;
        if right_to_left {
            gap = tab_x - bx.r;
            if gap < 0 && bx.l - tab_x < required_shift {
                required_shift = bx.l - tab_x;
            }
        } else {
            gap = bx.l - tab_x;
            if gap < 0 && bx.r - tab_x > required_shift {
                required_shift = bx.r - tab_x;
            }
        }
        if gap > 0 && gap < min_gap {
            min_gap = gap;
        }
    }
    (min_gap - required_shift.abs(), required_shift)
}

/// TabFind state
#[derive(Clone, Debug)]
pub struct TabFind {
    /// AlignedBlob (blob grid)
    pub ab: AlignedBlob,
    pub tvs: TabVectors,
    /// vectors_ (TabVector_LIST)
    pub vectors: ListId,
    /// dead_vectors_
    pub dead_vectors: ListId,
    /// v_it_ (persistent iterator over vectors_)
    pub v_it: EIt,
    pub vertical_skew: ICoord,
    pub resolution: i32,
    pub image_origin: ICoord,
    /// column_widths_ (ICOORDELT_LIST: (x, y))
    pub column_widths: Vec<(i32, i32)>,
    pub left_tab_boxes: Vec<u32>,
    pub right_tab_boxes: Vec<u32>,
}

/// `CommonWidth(width)`
pub fn common_width(column_widths: &[(i32, i32)], width: i32) -> bool {
    let width = width / K_COLUMN_WIDTH_FACTOR;
    column_widths
        .iter()
        .any(|&(x, y)| x - 1 <= width && width <= y + 1)
}

impl TabFind {
    /// `TabFind(gridsize, bleft, tright, vlines, vertical_x, vertical_y, resolution)`: the contents of `vlines`
    /// (in tvs) are moved into vectors_.
    pub fn new(
        gridsize: i32,
        bleft: ICoord,
        tright: ICoord,
        mut tvs: TabVectors,
        vlines: ListId,
        vertical_x: i32,
        vertical_y: i32,
        resolution: i32,
        bb: &[BlobNBox],
    ) -> TabFind {
        let vectors = tvs.new_list();
        let dead_vectors = tvs.new_list();
        let mut v_it = EIt::new(&tvs.l, vectors);
        v_it.add_list_after(&mut tvs.l, vlines);
        let mut tf = TabFind {
            ab: AlignedBlob::new(gridsize, bleft, tright),
            tvs,
            vectors,
            dead_vectors,
            v_it,
            vertical_skew: ICoord::new(0, 1),
            resolution,
            image_origin: ICoord::new(0, tright.y - 1),
            column_widths: Vec::new(),
            left_tab_boxes: Vec::new(),
            right_tab_boxes: Vec::new(),
        };
        tf.set_vertical_skew_and_parallelize(bb, vertical_x, vertical_y);
        tf
    }

    pub fn grid(&self) -> &BBGrid {
        &self.ab.grid
    }
    pub fn gridsize(&self) -> i32 {
        self.ab.grid.gridsize()
    }
    pub fn bleft(&self) -> ICoord {
        self.ab.grid.bleft()
    }
    pub fn tright(&self) -> ICoord {
        self.ab.grid.tright()
    }
    /// `WidthCB()` (with the current column_widths_)
    pub fn width_cb(&self) -> impl Fn(i32) -> bool + '_ {
        move |w| common_width(&self.column_widths, w)
    }
    pub fn common_width(&self, w: i32) -> bool {
        common_width(&self.column_widths, w)
    }

    fn view(&mut self) -> TabView<'_> {
        let (bleft, tright) = (self.bleft(), self.tright());
        TabView {
            tvs: &self.tvs,
            v_it: &mut self.v_it,
            vertical_skew: self.vertical_skew,
            bleft,
            tright,
        }
    }
    pub fn right_tab_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> u32 {
        self.view().right_tab_for_box(bx, crossing, extended)
    }
    pub fn left_tab_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> u32 {
        self.view().left_tab_for_box(bx, crossing, extended)
    }
    pub fn right_edge_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> i32 {
        self.view().right_edge_for_box(bx, crossing, extended)
    }
    pub fn left_edge_for_box(&mut self, bx: &TBox, crossing: bool, extended: bool) -> i32 {
        self.view().left_edge_for_box(bx, crossing, extended)
    }

    /// `InsertBlobsToGrid(h_spread, v_spread, blobs, grid)`; `grid` None = its own grid
    pub fn insert_blobs_to_grid(
        &mut self,
        h: &mut Heap,
        h_spread: bool,
        v_spread: bool,
        blobs: ListId,
        other: Option<&mut BBGrid>,
    ) {
        let ids = h.bbl.ids(blobs);
        match other {
            Some(g) => {
                for b in ids {
                    self.insert_blob(&mut h.bb, h_spread, v_spread, b, Some(g));
                }
            }
            None => {
                for b in ids {
                    self.insert_blob(&mut h.bb, h_spread, v_spread, b, None);
                }
            }
        }
    }
    /// `InsertBlob`
    pub fn insert_blob(
        &mut self,
        bb: &mut [BlobNBox],
        h_spread: bool,
        v_spread: bool,
        blob: u32,
        other: Option<&mut BBGrid>,
    ) -> bool {
        let bx = bb[blob as usize].bx;
        let lr = self.left_edge_for_box(&bx, false, false);
        let rr = self.right_edge_for_box(&bx, false, false);
        let lcr = self.left_edge_for_box(&bx, true, false);
        let rcr = self.right_edge_for_box(&bx, true, false);
        let b = &mut bb[blob as usize];
        b.left_rule = lr;
        b.right_rule = rr;
        b.left_crossing_rule = lcr;
        b.right_crossing_rule = rcr;
        if b.joined {
            return false;
        }
        let bbr: &[BlobNBox] = bb;
        let bxf = |i: u32| bbr[i as usize].bx;
        match other {
            Some(g) => g.insert_bbox(h_spread, v_spread, blob, &bxf),
            None => self.ab.grid.insert_bbox(h_spread, v_spread, blob, &bxf),
        }
        true
    }

    /// `SetBlockRuleEdges(block)`
    pub fn set_block_rule_edges(&mut self, h: &mut Heap, tb: u32) {
        let t = &h.to_blocks[tb as usize];
        let lists = [t.blobs, t.small_blobs, t.noise_blobs, t.large_blobs];
        for l in lists {
            self.set_blob_rule_edges(h, l);
        }
    }
    /// `SetBlobRuleEdges(blobs)`
    pub fn set_blob_rule_edges(&mut self, h: &mut Heap, blobs: ListId) {
        for b in h.bbl.ids(blobs) {
            let bx = h.bb[b as usize].bx;
            let lr = self.left_edge_for_box(&bx, false, false);
            let rr = self.right_edge_for_box(&bx, false, false);
            let lcr = self.left_edge_for_box(&bx, true, false);
            let rcr = self.right_edge_for_box(&bx, true, false);
            let x = &mut h.bb[b as usize];
            x.left_rule = lr;
            x.right_rule = rr;
            x.left_crossing_rule = lcr;
            x.right_crossing_rule = rcr;
        }
    }

    /// `FindTabVectors(hlines, image_blobs, block, ...)`: false = skew too large
    pub fn find_tab_vectors(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        pg: &mut PartGrid,
        hlines: ListId,
        image_blobs: ListId,
        tb: u32,
        min_gutter_width: i32,
        tabfind_aligned_gap_fraction: f64,
    ) -> Option<(FCoord, FCoord)> {
        self.find_initial_tab_vectors(
            h,
            Some(image_blobs),
            min_gutter_width,
            tabfind_aligned_gap_fraction,
            tb,
        );
        self.compute_column_widths(h, ps, pg);
        let vs = self.vertical_skew;
        let vectors = self.vectors;
        self.tvs
            .merge_similar_tab_vectors(&h.bb, vs, vectors, Some(&self.ab.grid));
        self.sort_vectors();
        self.cleanup_tabs(&h.bb);
        let (deskew, reskew) = self.deskew(h, hlines, image_blobs, tb)?;
        pg.deskew(ps, &h.bb, deskew);
        self.apply_tab_constraints();
        Some((deskew, reskew))
    }

    /// `DontFindTabVectors(image_blobs, block, deskew, reskew)`
    pub fn dont_find_tab_vectors(
        &mut self,
        h: &mut Heap,
        image_blobs: ListId,
        tb: u32,
    ) -> (FCoord, FCoord) {
        self.insert_blobs_to_grid(h, false, false, image_blobs, None);
        let blobs = h.to_blocks[tb as usize].blobs;
        self.insert_blobs_to_grid(h, true, false, blobs, None);
        (FCoord::new(1.0, 0.0), FCoord::new(1.0, 0.0))
    }

    /// `TidyBlobs(block)`
    pub fn tidy_blobs(&mut self, h: &mut Heap, tb: u32) {
        let (large, blobs) = (
            h.to_blocks[tb as usize].large_blobs,
            h.to_blocks[tb as usize].blobs,
        );
        let mut large_it = EIt::new(&h.bbl, large);
        let mut blob_it = EIt::new(&h.bbl, blobs);
        large_it.mark_cycle_pt();
        while !large_it.cycled_list(&h.bbl) {
            let lb = large_it.data();
            if h.bb[lb as usize].owner != NIL {
                let e = large_it.extract(&mut h.bbl);
                blob_it.add_to_end(&mut h.bbl, e);
            }
            large_it.forward(&h.bbl);
        }
        h.to_block_delete_unowned_noise(tb);
    }

    /// `FindInitialTabVectors(image_blobs, min_gutter_width, tabfind_aligned_gap_fraction, block)`
    pub fn find_initial_tab_vectors(
        &mut self,
        h: &mut Heap,
        image_blobs: Option<ListId>,
        min_gutter_width: i32,
        tabfind_aligned_gap_fraction: f64,
        tb: u32,
    ) {
        if let Some(ib) = image_blobs {
            self.insert_blobs_to_grid(h, true, false, ib, None);
        }
        let blobs = h.to_blocks[tb as usize].blobs;
        self.insert_blobs_to_grid(h, true, false, blobs, None);
        self.find_tab_boxes(&mut h.bb, min_gutter_width, tabfind_aligned_gap_fraction);
        self.find_all_tab_vectors(&mut h.bb, min_gutter_width);
        let vs = self.vertical_skew;
        let vectors = self.vectors;
        self.tvs
            .merge_similar_tab_vectors(&h.bb, vs, vectors, Some(&self.ab.grid));
        self.sort_vectors();
        self.evaluate_tabs(&h.bb);
        self.mark_vertical_text(&mut h.bb);
    }

    /// `FindTabBoxes(min_gutter_width, tabfind_aligned_gap_fraction)`
    fn find_tab_boxes(&mut self, bb: &mut [BlobNBox], min_gutter_width: i32, frac: f64) {
        self.left_tab_boxes.clear();
        self.right_tab_boxes.clear();
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.ab.grid);
        let mut all = Vec::new();
        loop {
            let bbox = {
                let bbr: &[BlobNBox] = bb;
                gs.next_full_search(&self.ab.grid, &|i| bbr[i as usize].bx)
            };
            if bbox == NIL {
                break;
            }
            all.push(bbox);
        }
        // TestBoxForTabs reads boxes, rules and leader flags and writes only the box's own tab types:
        // evaluated in parallel, applied in grid order (same result)
        let bbr: &[BlobNBox] = bb;
        let types = super::par::map(&all, 128, |&b| {
            self.box_tab_types(bbr, b, min_gutter_width, frac)
        });
        for (&bbox, (lt, rt)) in all.iter().zip(types) {
            bb[bbox as usize].left_tab_type = lt;
            bb[bbox as usize].right_tab_type = rt;
            if lt != TabType::None || rt != TabType::None {
                if lt != TabType::None {
                    self.left_tab_boxes.push(bbox);
                }
                if rt != TabType::None {
                    self.right_tab_boxes.push(bbox);
                }
            }
        }
        let bbr: &[BlobNBox] = bb;
        super::sort::sort(&mut self.left_tab_boxes, |a, b| {
            sort_by_box_left(&bbr[*a as usize].bx, &bbr[*b as usize].bx) < 0
        });
        super::sort::sort(&mut self.right_tab_boxes, |a, b| {
            sort_right_to_left(&bbr[*a as usize].bx, &bbr[*b as usize].bx) < 0
        });
    }

    /// `TestBoxForTabs(bbox, min_gutter_width, tabfind_aligned_gap_fraction)`
    fn test_box_for_tabs(
        &self,
        bb: &mut [BlobNBox],
        bbox: u32,
        min_gutter_width: i32,
        frac: f64,
    ) -> bool {
        let (lt, rt) = self.box_tab_types(bb, bbox, min_gutter_width, frac);
        bb[bbox as usize].left_tab_type = lt;
        bb[bbox as usize].right_tab_type = rt;
        lt != TabType::None || rt != TabType::None
    }

    /// The (left, right) tab types `TestBoxForTabs` assigns to the box.
    fn box_tab_types(
        &self,
        bb: &[BlobNBox],
        bbox: u32,
        min_gutter_width: i32,
        frac: f64,
    ) -> (TabType, TabType) {
        let grid = &self.ab.grid;
        let mut rs = GridSearch::new();
        let bx = bb[bbox as usize].bx;
        let left_column_edge = bb[bbox as usize].left_rule;
        let right_column_edge = bb[bbox as usize].right_rule;
        let (left_x, right_x, top_y, bottom_y) = (bx.l, bx.r, bx.t, bx.b);
        let height = bx.height();
        let gridsize = grid.gridsize();
        let radius = (height * K_TAB_RADIUS_FACTOR + gridsize - 1) / gridsize;
        rs.start_rad_search(grid, (left_x + right_x) / 2, (top_y + bottom_y) / 2, radius);
        let mut min_spacing = (height as f64 * frac) as i32;
        if min_gutter_width > min_spacing {
            min_spacing = min_gutter_width;
        }
        let mut min_ragged_gutter = K_RAGGED_GUTTER_MULTIPLE * gridsize;
        if min_gutter_width > min_ragged_gutter {
            min_ragged_gutter = min_gutter_width;
        }
        let target_right = left_x - min_spacing;
        let target_left = right_x + min_spacing;
        let mut is_left_tab = true;
        let mut is_right_tab = true;
        let mut maybe_ragged_left = true;
        let mut maybe_ragged_right = true;
        let mut maybe_left_tab_up = 0;
        let mut maybe_right_tab_up = 0;
        let mut maybe_left_tab_down = 0;
        let mut maybe_right_tab_down = 0;
        const NEG: i32 = -i32::MAX;
        if bb[bbox as usize].leader_on_left {
            is_left_tab = false;
            maybe_ragged_left = false;
            maybe_left_tab_up = NEG;
            maybe_left_tab_down = NEG;
        }
        if bb[bbox as usize].leader_on_right {
            is_right_tab = false;
            maybe_ragged_right = false;
            maybe_right_tab_up = NEG;
            maybe_right_tab_down = NEG;
        }
        let alignment_tolerance = (self.resolution as f64 * K_ALIGNED_FRACTION) as i32;
        loop {
            let neighbour = rs.next_rad_search(grid);
            if neighbour == NIL {
                break;
            }
            if neighbour == bbox {
                continue;
            }
            let nb = &bb[neighbour as usize];
            let nbox = nb.bx;
            let (n_left, n_right) = (nbox.l, nbox.r);
            if n_right > right_column_edge
                || n_left < left_column_edge
                || left_x < nb.left_rule
                || right_x > nb.right_rule
            {
                continue;
            }
            let n_mid_x = (n_left + n_right) / 2;
            let n_mid_y = (nbox.t + nbox.b) / 2;
            if n_mid_x <= left_x && n_right >= target_right {
                is_left_tab = false;
                if n_mid_y < top_y {
                    maybe_left_tab_down = NEG;
                }
                if n_mid_y > bottom_y {
                    maybe_left_tab_up = NEG;
                }
            } else if nearly_equal(left_x, n_left, alignment_tolerance) {
                if n_mid_y > top_y && maybe_left_tab_up > NEG {
                    maybe_left_tab_up += 1;
                }
                if n_mid_y < bottom_y && maybe_left_tab_down > NEG {
                    maybe_left_tab_down += 1;
                }
            } else if n_left < left_x && n_right >= left_x {
                if n_mid_y > top_y && maybe_left_tab_up > NEG {
                    maybe_left_tab_up -= 1;
                }
                if n_mid_y < bottom_y && maybe_left_tab_down > NEG {
                    maybe_left_tab_down -= 1;
                }
            }
            if n_left < left_x && nbox.y_overlap(&bx) && n_right >= target_right {
                maybe_ragged_left = false;
            }
            if n_mid_x >= right_x && n_left <= target_left {
                is_right_tab = false;
                if n_mid_y < top_y {
                    maybe_right_tab_down = NEG;
                }
                if n_mid_y > bottom_y {
                    maybe_right_tab_up = NEG;
                }
            } else if nearly_equal(right_x, n_right, alignment_tolerance) {
                if n_mid_y > top_y && maybe_right_tab_up > NEG {
                    maybe_right_tab_up += 1;
                }
                if n_mid_y < bottom_y && maybe_right_tab_down > NEG {
                    maybe_right_tab_down += 1;
                }
            } else if n_right > right_x && n_left <= right_x {
                if n_mid_y > top_y && maybe_right_tab_up > NEG {
                    maybe_right_tab_up -= 1;
                }
                if n_mid_y < bottom_y && maybe_right_tab_down > NEG {
                    maybe_right_tab_down -= 1;
                }
            }
            if n_right > right_x && nbox.y_overlap(&bx) && n_left <= target_left {
                maybe_ragged_right = false;
            }
            if maybe_left_tab_down == NEG
                && maybe_left_tab_up == NEG
                && maybe_right_tab_down == NEG
                && maybe_right_tab_up == NEG
            {
                break;
            }
        }
        let lt = if is_left_tab || maybe_left_tab_up > 1 || maybe_left_tab_down > 1 {
            TabType::MaybeAligned
        } else if maybe_ragged_left && self.confirm_ragged_left(bb, bbox, min_ragged_gutter) {
            TabType::MaybeRagged
        } else {
            TabType::None
        };
        let rt = if is_right_tab || maybe_right_tab_up > 1 || maybe_right_tab_down > 1 {
            TabType::MaybeAligned
        } else if maybe_ragged_right && self.confirm_ragged_right(bb, bbox, min_ragged_gutter) {
            TabType::MaybeRagged
        } else {
            TabType::None
        };
        (lt, rt)
    }

    fn confirm_ragged_left(&self, bb: &[BlobNBox], bbox: u32, min_gutter: i32) -> bool {
        let mut sb = bb[bbox as usize].bx;
        sb.set_right(sb.l);
        sb.set_left(sb.l - min_gutter);
        self.nothing_y_overlaps_in_box(bb, &sb, &bb[bbox as usize].bx)
    }
    fn confirm_ragged_right(&self, bb: &[BlobNBox], bbox: u32, min_gutter: i32) -> bool {
        let mut sb = bb[bbox as usize].bx;
        sb.set_left(sb.r);
        sb.set_right(sb.r + min_gutter);
        self.nothing_y_overlaps_in_box(bb, &sb, &bb[bbox as usize].bx)
    }
    fn nothing_y_overlaps_in_box(
        &self,
        bb: &[BlobNBox],
        search_box: &TBox,
        target_box: &TBox,
    ) -> bool {
        let mut rs = GridSearch::new();
        rs.start_rect_search(&self.ab.grid, search_box);
        loop {
            let blob = rs.next_rect_search(&self.ab.grid, &|i| bb[i as usize].bx);
            if blob == NIL {
                break;
            }
            let bx = bb[blob as usize].bx;
            if bx.y_overlap(target_box) && bx != *target_box {
                return false;
            }
        }
        true
    }

    /// `FindAllTabVectors(min_gutter_width)`
    fn find_all_tab_vectors(&mut self, bb: &mut [BlobNBox], min_gutter_width: i32) {
        let dummy = self.tvs.new_list();
        let mut vertical_x = 0;
        let mut vertical_y = 1;
        let mut search_size = K_MIN_VERTICAL_SEARCH;
        while search_size < K_MAX_VERTICAL_SEARCH {
            let mut vector_count = self.find_tab_vectors_of(
                bb,
                search_size,
                TabAlignment::LeftAligned,
                min_gutter_width,
                dummy,
                &mut vertical_x,
                &mut vertical_y,
            );
            vector_count += self.find_tab_vectors_of(
                bb,
                search_size,
                TabAlignment::RightAligned,
                min_gutter_width,
                dummy,
                &mut vertical_x,
                &mut vertical_y,
            );
            if vector_count > 0 {
                break;
            }
            search_size += K_MIN_VERTICAL_SEARCH;
        }
        // dummy_vectors.clear(): the vectors are deleted
        for v in self.tvs.ids(dummy) {
            self.tvs.v[v as usize].deleted = true;
        }
        self.tvs.clear_list(dummy);
        for &b in &self.left_tab_boxes {
            if bb[b as usize].left_tab_type == TabType::Confirmed {
                bb[b as usize].left_tab_type = TabType::MaybeAligned;
            }
        }
        for &b in &self.right_tab_boxes {
            if bb[b as usize].right_tab_type == TabType::Confirmed {
                bb[b as usize].right_tab_type = TabType::MaybeAligned;
            }
        }
        self.find_tab_vectors_of(
            bb,
            K_MAX_VERTICAL_SEARCH,
            TabAlignment::LeftAligned,
            min_gutter_width,
            dummy,
            &mut vertical_x,
            &mut vertical_y,
        );
        self.find_tab_vectors_of(
            bb,
            K_MAX_VERTICAL_SEARCH,
            TabAlignment::RightAligned,
            min_gutter_width,
            dummy,
            &mut vertical_x,
            &mut vertical_y,
        );
        self.find_tab_vectors_of(
            bb,
            K_MAX_RAGGED_SEARCH,
            TabAlignment::LeftRagged,
            min_gutter_width,
            dummy,
            &mut vertical_x,
            &mut vertical_y,
        );
        self.find_tab_vectors_of(
            bb,
            K_MAX_RAGGED_SEARCH,
            TabAlignment::RightRagged,
            min_gutter_width,
            dummy,
            &mut vertical_x,
            &mut vertical_y,
        );
        let mut v_it = EIt::new(&self.tvs.l, self.vectors);
        v_it.add_list_after(&mut self.tvs.l, dummy);
        self.set_vertical_skew_and_parallelize(bb, vertical_x, vertical_y);
    }

    /// `FindTabVectors(search_size_multiple, alignment, min_gutter_width, vectors, &vx, &vy)`
    fn find_tab_vectors_of(
        &mut self,
        bb: &mut [BlobNBox],
        search_size_multiple: i32,
        alignment: TabAlignment,
        min_gutter_width: i32,
        vectors: ListId,
        vertical_x: &mut i32,
        vertical_y: &mut i32,
    ) -> i32 {
        let mut vector_count = 0;
        let right =
            alignment == TabAlignment::RightAligned || alignment == TabAlignment::RightRagged;
        let boxes = if right {
            self.right_tab_boxes.clone()
        } else {
            self.left_tab_boxes.clone()
        };
        for bbox in boxes {
            let t = if right {
                bb[bbox as usize].right_tab_type
            } else {
                bb[bbox as usize].left_tab_type
            };
            if t == TabType::MaybeAligned {
                let height = bb[bbox as usize].bx.height().max(self.gridsize());
                let params = AlignedBlobParams::new_tab(
                    *vertical_x,
                    *vertical_y,
                    height,
                    search_size_multiple,
                    min_gutter_width,
                    self.resolution,
                    alignment,
                );
                if let Some(v) = self.ab.find_vertical_alignment(
                    &mut self.tvs,
                    bb,
                    params,
                    bbox,
                    vertical_x,
                    vertical_y,
                ) {
                    vector_count += 1;
                    self.tvs.push_back(vectors, v);
                }
            }
        }
        vector_count
    }

    /// `SetVerticalSkewAndParallelize(vertical_x, vertical_y)`
    pub fn set_vertical_skew_and_parallelize(
        &mut self,
        bb: &[BlobNBox],
        vertical_x: i32,
        vertical_y: i32,
    ) {
        self.vertical_skew = set_with_shrink(vertical_x, vertical_y);
        self.v_it = EIt::new(&self.tvs.l, self.vectors);
        for v in self.tvs.ids(self.vectors) {
            let vs = self.vertical_skew;
            self.tvs.fit(bb, v, vs, true);
        }
        self.sort_vectors();
    }

    /// `SortVectors`
    pub fn sort_vectors(&mut self) {
        let v = &self.tvs.v;
        self.tvs.l.sort(self.vectors, |a, b| {
            TabVector::sort_vectors_by_key(&v[a as usize], &v[b as usize])
        });
        self.v_it = EIt::new(&self.tvs.l, self.vectors);
    }

    /// `EvaluateTabs`
    fn evaluate_tabs(&mut self, bb: &[BlobNBox]) {
        let mut rule_it = EIt::new(&self.tvs.l, self.vectors);
        rule_it.mark_cycle_pt();
        while !rule_it.cycled_list(&self.tvs.l) {
            let tab = rule_it.data();
            if !self.tvs.v[tab as usize].is_separator() {
                let vs = self.vertical_skew;
                let (bleft, tright) = (self.bleft(), self.tright());
                {
                    let mut f = Finder {
                        grid: &self.ab.grid,
                        bb,
                        v_it: &mut self.v_it,
                        vertical_skew: vs,
                        bleft,
                        tright,
                    };
                    self.tvs.evaluate(bb, tab, vs, &mut f);
                }
                if self.tvs.box_count(tab) < K_MIN_EVALUATED_TABS {
                    rule_it.extract(&mut self.tvs.l);
                    self.tvs.v[tab as usize].deleted = true;
                    self.v_it = EIt::new(&self.tvs.l, self.vectors);
                }
            }
            rule_it.forward(&self.tvs.l);
        }
    }

    /// `ComputeColumnWidths(tab_win, part_grid)`
    fn compute_column_widths(&mut self, h: &mut Heap, ps: &mut Parts, pg: &PartGrid) {
        let col_widths_size = (self.tright().x - self.bleft().x) / K_COLUMN_WIDTH_FACTOR;
        let mut col_widths = Stats::new(0, col_widths_size);
        self.apply_partitions_to_column_widths(h, ps, pg, Some(&mut col_widths));
        self.make_column_widths(col_widths_size, &mut col_widths);
        self.apply_partitions_to_column_widths(h, ps, pg, None);
    }

    /// `ApplyPartitionsToColumnWidths(part_grid, col_widths)`
    fn apply_partitions_to_column_widths(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        pg: &PartGrid,
        mut col_widths: Option<&mut Stats>,
    ) {
        for part in pg.all_parts(ps) {
            let ids = ps.boxes(part);
            if ids.is_empty() {
                continue;
            }
            let left_blob = ids[0];
            let right_blob = *ids.last().unwrap();
            let lbx = h.bb[left_blob as usize].bx;
            let rbx = h.bb[right_blob as usize].bx;
            let mut left_vector = self.left_tab_for_box(&lbx, true, false);
            if left_vector == NIL || self.tvs.v[left_vector as usize].is_right_tab() {
                continue;
            }
            let mut right_vector = self.right_tab_for_box(&rbx, true, false);
            if right_vector == NIL || self.tvs.v[right_vector as usize].is_left_tab() {
                continue;
            }
            let line_left = self.tvs.v[left_vector as usize].x_at_y(lbx.b);
            let line_right = self.tvs.v[right_vector as usize].x_at_y(rbx.b);
            let mut width = line_right - line_left;
            if let Some(cw) = col_widths.as_deref_mut() {
                self.add_partner_vector(
                    &h.bb,
                    left_blob,
                    right_blob,
                    &mut left_vector,
                    &mut right_vector,
                );
                if width >= K_MIN_COLUMN_WIDTH {
                    cw.add(width / K_COLUMN_WIDTH_FACTOR, 1);
                }
            } else {
                width /= K_COLUMN_WIDTH_FACTOR;
                let true_width = ps[part].bounding_box.width() / K_COLUMN_WIDTH_FACTOR;
                for w in self.column_widths.iter_mut() {
                    if nearly_equal(width, w.1, 1) {
                        if true_width <= w.1 && true_width > w.0 {
                            w.0 = true_width;
                        }
                        break;
                    }
                }
            }
        }
    }

    /// `MakeColumnWidths(col_widths_size, col_widths)`
    fn make_column_widths(&mut self, col_widths_size: i32, col_widths: &mut Stats) {
        let total_col_count = col_widths.get_total();
        while col_widths.get_total() > 0 {
            let width = col_widths.mode();
            let mut col_count = col_widths.pile_count(width);
            col_widths.add(width, -col_count);
            let mut left = width - 1;
            while left > 0 && col_widths.pile_count(left) > 0 {
                let n = col_widths.pile_count(left);
                col_count += n;
                col_widths.add(left, -n);
                left -= 1;
            }
            let mut right = width + 1;
            while right < col_widths_size && col_widths.pile_count(right) > 0 {
                let n = col_widths.pile_count(right);
                col_count += n;
                col_widths.add(right, -n);
                right += 1;
            }
            if col_count > K_MIN_LINES_IN_COLUMN
                && col_count as f64 > K_MIN_FRACTIONAL_LINES_IN_COLUMN * total_col_count as f64
            {
                self.column_widths.push((0, width));
            }
        }
    }

    /// `MarkVerticalText`
    fn mark_vertical_text(&mut self, bb: &mut [BlobNBox]) {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.ab.grid);
        loop {
            let blob = {
                let bbr: &[BlobNBox] = bb;
                gs.next_full_search(&self.ab.grid, &|i| bbr[i as usize].bx)
            };
            if blob == NIL {
                break;
            }
            if bb[blob as usize].region_type < RegionType::Unknown {
                continue;
            }
            if bb[blob as usize].uniquely_vertical() {
                bb[blob as usize].region_type = RegionType::VertText;
            }
        }
    }

    /// `FindMedianGutterWidth(lines)`
    fn find_median_gutter_width(&self, lines: ListId) -> i32 {
        let mut prev_right = -1;
        let max_gap = (K_MAX_GUTTER_WIDTH_ABSOLUTE * self.resolution as f64) as i32;
        let mut gaps = Stats::new(0, max_gap - 1);
        let mut heights = Stats::new(0, max_gap - 1);
        for v in self.tvs.ids(lines) {
            let partner = self.tvs.get_single_partner(v);
            let tv = &self.tvs.v[v as usize];
            if !tv.is_left_tab() || tv.is_separator() || partner == NIL {
                continue;
            }
            let pv = &self.tvs.v[partner as usize];
            heights.add(pv.startpt.x - tv.startpt.x, 1);
            if prev_right > 0 && tv.startpt.x > prev_right {
                gaps.add(tv.startpt.x - prev_right, 1);
            }
            prev_right = pv.startpt.x;
        }
        if gaps.get_total() < K_MIN_LINES_IN_COLUMN {
            return 0;
        }
        gaps.median() as i32
    }

    /// `AddPartnerVector(left_blob, right_blob, left, right)`
    fn add_partner_vector(
        &mut self,
        bb: &[BlobNBox],
        left_blob: u32,
        right_blob: u32,
        left: &mut u32,
        right: &mut u32,
    ) {
        let left_box = bb[left_blob as usize].bx;
        let right_box = bb[right_blob as usize].bx;
        if self.tvs.v[*left as usize].is_separator() {
            let v = self.left_tab_for_box(&left_box, true, true);
            if v != NIL
                && v != *left
                && self.tvs.v[v as usize].is_left_tab()
                && self.tvs.v[v as usize].x_at_y(left_box.t)
                    > self.tvs.v[*left as usize].x_at_y(left_box.t)
            {
                *left = v;
                self.tvs.extend_to_box(bb, *left, left_blob);
            } else {
                let vs = self.vertical_skew;
                *left =
                    self.tvs
                        .new_ragged_copy(bb, *left, TabAlignment::LeftRagged, vs, left_blob);
                self.add_sorted_vector(*left);
                self.v_it.move_to_first(&self.tvs.l);
            }
        }
        if self.tvs.v[*right as usize].is_separator() {
            let v = self.right_tab_for_box(&right_box, true, true);
            if v != NIL
                && v != *right
                && self.tvs.v[v as usize].is_right_tab()
                && self.tvs.v[v as usize].x_at_y(right_box.t)
                    < self.tvs.v[*right as usize].x_at_y(right_box.t)
            {
                *right = v;
                self.tvs.extend_to_box(bb, *right, right_blob);
            } else {
                let vs = self.vertical_skew;
                *right =
                    self.tvs
                        .new_ragged_copy(bb, *right, TabAlignment::RightRagged, vs, right_blob);
                self.add_sorted_vector(*right);
                self.v_it.move_to_first(&self.tvs.l);
            }
        }
        self.tvs.add_partner(*left, *right);
        self.tvs.add_partner(*right, *left);
    }

    /// `vectors_.add_sorted(SortVectorsByKey, v)` (ELIST2 add_sorted, unique=false)
    fn add_sorted_vector(&mut self, id: u32) {
        let v = &self.tvs.v;
        let cmp = |a: u32, b: u32| TabVector::sort_vectors_by_key(&v[a as usize], &v[b as usize]);
        self.tvs.l.add_sorted_and_find(self.vectors, cmp, false, id);
    }

    /// `CleanupTabs`
    fn cleanup_tabs(&mut self, bb: &[BlobNBox]) {
        let mut it = EIt::new(&self.tvs.l, self.vectors);
        let mut dead_it = EIt::new(&self.tvs.l, self.dead_vectors);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.tvs.l) {
            let v = it.data();
            if self.tvs.v[v as usize].is_separator() || self.tvs.partnerless(v) {
                let e = it.extract(&mut self.tvs.l);
                dead_it.add_after_then_move(&mut self.tvs.l, e);
                self.v_it = EIt::new(&self.tvs.l, self.vectors);
            } else {
                let vs = self.vertical_skew;
                let (bleft, tright) = (self.bleft(), self.tright());
                let mut f = Finder {
                    grid: &self.ab.grid,
                    bb,
                    v_it: &mut self.v_it,
                    vertical_skew: vs,
                    bleft,
                    tright,
                };
                self.tvs.fit_and_evaluate_if_needed(bb, v, vs, &mut f);
            }
            it.forward(&self.tvs.l);
        }
    }

    /// `RotateBlobList(rotation, blobs)`
    pub fn rotate_blob_list(h: &mut Heap, rotation: FCoord, blobs: ListId) {
        for b in h.bbl.ids(blobs) {
            h.rotate_box(b, rotation);
        }
    }

    /// `Deskew(hlines, image_blobs, block, deskew, reskew)`
    fn deskew(
        &mut self,
        h: &mut Heap,
        hlines: ListId,
        image_blobs: ListId,
        tb: u32,
    ) -> Option<(FCoord, FCoord)> {
        let (deskew, reskew) = self.compute_deskew_vectors();
        if (deskew.x as f64) < K_COS_MAX_SKEW_ANGLE {
            return None;
        }
        let t = &h.to_blocks[tb as usize];
        let lists = [image_blobs, t.blobs, t.small_blobs, t.noise_blobs];
        for l in lists {
            TabFind::rotate_blob_list(h, deskew, l);
        }
        for v in self.tvs.ids(hlines) {
            self.tvs.v[v as usize].rotate(deskew);
        }
        for v in self.tvs.ids(self.dead_vectors) {
            self.tvs.v[v as usize].rotate(deskew);
        }
        self.set_vertical_skew_and_parallelize(&h.bb, 0, 1);
        let mut grid_box = TBox::from_pts(self.bleft(), self.tright());
        grid_box.rotate_large(deskew);
        let gs = self.gridsize();
        self.ab
            .grid
            .init(gs, grid_box.botleft(), grid_box.topright());
        self.insert_blobs_to_grid(h, false, false, image_blobs, None);
        let blobs = h.to_blocks[tb as usize].blobs;
        self.insert_blobs_to_grid(h, true, false, blobs, None);
        Some((deskew, reskew))
    }

    /// `ResetForVerticalText(rotate, horizontal_lines, min_gutter_width)`
    pub fn reset_for_vertical_text(
        &mut self,
        rotate: FCoord,
        horizontal_lines: ListId,
        min_gutter_width: &mut i32,
    ) {
        let ex_verticals = self.tvs.new_list();
        let mut ex_v_it = EIt::new(&self.tvs.l, ex_verticals);
        let vlines = self.tvs.new_list();
        let mut v_it2 = EIt::new(&self.tvs.l, vlines);
        while !self.v_it.empty(&self.tvs.l) {
            let v = self.v_it.extract(&mut self.tvs.l);
            if self.tvs.v[v as usize].is_separator() {
                self.tvs.v[v as usize].rotate(rotate);
                ex_v_it.add_after_then_move(&mut self.tvs.l, v);
            } else {
                v_it2.add_after_then_move(&mut self.tvs.l, v);
            }
            self.v_it.forward(&self.tvs.l);
        }
        let median_gutter = self.find_median_gutter_width(vlines);
        if median_gutter > *min_gutter_width {
            *min_gutter_width = median_gutter;
        }
        for h in self.tvs.ids(horizontal_lines) {
            self.tvs.v[h as usize].rotate(rotate);
        }
        self.v_it.add_list_after(&mut self.tvs.l, horizontal_lines);
        self.v_it.move_to_first(&self.tvs.l);
        let mut h_it = EIt::new(&self.tvs.l, horizontal_lines);
        h_it.add_list_after(&mut self.tvs.l, ex_verticals);
        let mut grid_box = TBox::from_pts(self.bleft(), self.tright());
        grid_box.rotate_large(rotate);
        let gs = self.gridsize();
        self.ab
            .grid
            .init(gs, grid_box.botleft(), grid_box.topright());
    }

    /// `Reset`: deletes non-separator vectors, empties the grid
    pub fn reset(&mut self) {
        self.v_it.move_to_first(&self.tvs.l);
        self.v_it.mark_cycle_pt();
        while !self.v_it.cycled_list(&self.tvs.l) {
            let v = self.v_it.data();
            if !self.tvs.v[v as usize].is_separator() {
                self.v_it.extract(&mut self.tvs.l);
                self.tvs.v[v as usize].deleted = true;
            }
            self.v_it.forward(&self.tvs.l);
        }
        self.ab.grid.clear();
    }

    /// `ReflectInYAxis`
    pub fn reflect_in_y_axis(&mut self) {
        let temp = self.tvs.new_list();
        let mut temp_it = EIt::new(&self.tvs.l, temp);
        self.v_it.move_to_first(&self.tvs.l);
        while !self.v_it.empty(&self.tvs.l) {
            let v = self.v_it.extract(&mut self.tvs.l);
            self.v_it.forward(&self.tvs.l);
            self.tvs.v[v as usize].reflect_in_y_axis();
            temp_it.add_before_then_move(&mut self.tvs.l, v);
        }
        self.v_it.add_list_after(&mut self.tvs.l, temp);
        self.v_it.move_to_first(&self.tvs.l);
        let mut grid_box = TBox::from_pts(self.bleft(), self.tright());
        let tmp = grid_box.l;
        grid_box.set_left(-grid_box.r);
        grid_box.set_right(-tmp);
        let gs = self.gridsize();
        self.ab
            .grid
            .init(gs, grid_box.botleft(), grid_box.topright());
    }

    /// `ComputeDeskewVectors` -> (deskew, reskew)
    fn compute_deskew_vectors(&self) -> (FCoord, FCoord) {
        let vs = self.vertical_skew;
        let length = (vs.dot(vs) as f64).sqrt();
        let deskew = FCoord::new((vs.y as f64 / length) as f32, (vs.x as f64 / length) as f32);
        let reskew = FCoord::new(deskew.x, -deskew.y);
        (deskew, reskew)
    }

    /// `ApplyTabConstraints`
    fn apply_tab_constraints(&mut self) {
        let ids = self.tvs.ids(self.vectors);
        for &v in &ids {
            self.tvs.setup_constraints(v);
        }
        for &v in &ids {
            self.tvs.setup_partner_constraints(v);
        }
        let n = ids.len();
        for i in 0..n {
            let v = ids[i];
            if !self.tvs.v[v as usize].is_right_tab() {
                continue;
            }
            // partner_it(it); forward until at_first: i+1 .. n-1
            for &partner in &ids[i + 1..] {
                let (pv, vv) = (&self.tvs.v[partner as usize], &self.tvs.v[v as usize]);
                if !pv.is_left_tab() || vv.v_overlap(pv) == 0 {
                    continue;
                }
                self.tvs.setup_partner_constraints_with(v, partner);
            }
        }
        for &v in &ids {
            if !self.tvs.v[v as usize].is_separator() {
                self.tvs.apply_constraints(v);
            }
        }
    }

    /// `ColPartitionGrid::SetTabStops(this)`
    pub fn set_tab_stops(&mut self, ps: &mut Parts, pg: &PartGrid) {
        for part in pg.all_parts(ps) {
            let pb = ps[part].bounding_box;
            let mut left_line = self.left_tab_for_box(&pb, true, false);
            if left_line != NIL && !self.tvs.v[left_line as usize].is_left_tab() {
                left_line = self.left_tab_for_box(&pb, false, false);
            }
            if left_line != NIL && self.tvs.v[left_line as usize].is_left_tab() {
                let k = self.tvs.v[left_line as usize].sort_key;
                ps[part].set_left_tab(Some(k));
            }
            let mut right_line = self.right_tab_for_box(&pb, true, false);
            if right_line != NIL && !self.tvs.v[right_line as usize].is_right_tab() {
                right_line = self.right_tab_for_box(&pb, false, false);
            }
            if right_line != NIL && self.tvs.v[right_line as usize].is_right_tab() {
                let k = self.tvs.v[right_line as usize].sort_key;
                ps[part].set_right_tab(Some(k));
            }
            let cw = self.column_widths.clone();
            ps.set_column_goodness(part, &|w| common_width(&cw, w));
        }
    }
}
