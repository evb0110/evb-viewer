// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/strokewidth.cpp
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! strokewidth.cpp port: StrokeWidth — a blob grid that grades blobs by their neighbourhood in the grid, stroke
//! width similarity and text line direction (horizontal/vertical) and forms the first ColPartitions (text chains,
//! leaders, diacritics, remaining blobs).
//!
//! Debug / ScrollView code dropped (textord_tabfind_show_strokewidths = 0).
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::bbgrid::{BBGrid, GridSearch, sort_by_box_left};
use super::blobbox::{
    BND_ABOVE, BND_BELOW, BND_LEFT, BND_RIGHT, BlobNBox, FlowType, Heap, RegionType,
};
use super::ccnontextdetect::insert_blob_list;
use super::colpart::{Parts, different_sizes, unmergeable_type, very_different_sizes};
use super::colpartgrid::{PartGrid, blank_image_in_between};
use super::denorm::Denorm;
use super::elist::{EIt, ListId, NIL};
use super::geom::{FCoord, ICoord, Stats, TBox, int_cast_rounded};
use super::textlineprojection::TextlineProjection;
use super::textord::psm;

const K_STROKE_WIDTH_FRACTION_TOLERANCE: f64 = 0.125;
const K_STROKE_WIDTH_TOLERANCE: f64 = 1.5;
const K_STROKE_WIDTH_FRACTION_CJK: f64 = 0.25;
const K_STROKE_WIDTH_CJK: f64 = 2.0;
const K_CJK_RADIUS: i32 = 2;
const K_CJK_BROKEN_DISTANCE_FRACTION: f64 = 0.25;
const K_CJK_MAX_COMPONENTS: i32 = 8;
const K_CJK_ASPECT_RATIO: f64 = 1.25;
const K_CJK_ASPECT_RATIO_INCREASE: f64 = 1.0625;
const K_MAX_CJK_SIZE_RATIO: i32 = 5;
const K_BROKEN_CJK_ITERATION_FRACTION: f64 = 0.125;
const K_DIACRITIC_X_PAD_RATIO: f64 = 7.0;
const K_DIACRITIC_Y_PAD_RATIO: f64 = 1.75;
const K_MIN_DIACRITIC_SIZE_RATIO: f64 = 1.0625;
const K_MAX_DIACRITIC_DISTANCE_RATIO: f64 = 1.25;
const K_MAX_DIACRITIC_GAP_TO_BASE_CHAR_HEIGHT: f64 = 1.0;
const K_LINE_TRAP_LONGEST: i32 = 4;
const K_LINE_TRAP_SHORTEST: i32 = 2;
const K_MOSTLY_ONE_DIR_RATIO: i32 = 3;
const K_LINE_RESIDUE_ASPECT_RATIO: f64 = 8.0;
const K_LINE_RESIDUE_PAD_RATIO: i32 = 3;
const K_LINE_RESIDUE_SIZE_RATIO: f64 = 1.75;
const K_SIZE_RATIO_TO_REJECT: f32 = 2.0;
const K_NEIGHBOUR_SEARCH_FACTOR: f64 = 2.5;
const K_NOISE_OVERLAP_GROWTH_FACTOR: f64 = 4.0;
const K_NOISE_OVERLAP_AREA_FACTOR: f64 = 1.0 / 512.0;

/// State valid during GradeBlobsIntoPartitions (nontext_map_, projection_, denorm_)
struct Grade<'a> {
    nontext: &'a super::pbits::PBits,
    proj: &'a TextlineProjection,
    denorm: &'a Denorm,
}

/// `DirOtherWay`
fn dir_other_way(d: usize) -> usize {
    d ^ 2
}

/// CLIST `add_sorted(SortByBoxLeft<BLOBNBOX>, unique=true, blob)` (on a Vec)
fn add_sorted_blob(bb: &[BlobNBox], v: &mut Vec<u32>, id: u32) {
    let cmp = |a: u32, b: u32| sort_by_box_left(&bb[a as usize].bx, &bb[b as usize].bx);
    match v.last() {
        None => {
            v.push(id);
            return;
        }
        Some(&last) => {
            if cmp(last, id) < 0 {
                v.push(id);
                return;
            }
            if last == id {
                return;
            }
        }
    }
    for i in 0..v.len() {
        if v[i] == id {
            return;
        }
        if cmp(v[i], id) > 0 {
            v.insert(i, id);
            return;
        }
    }
    v.push(id);
}

/// `ListNeighbours`: the (unique) neighbours of `blob` are added to `out`. The users only count the list's
/// members, so it is kept as an unsorted set (C++ keeps it sorted by box left).
fn list_neighbours(bb: &[BlobNBox], blob: u32, out: &mut Vec<u32>) {
    for dir in 0..4 {
        let n = bb[blob as usize].neighbours[dir];
        if n != NIL && !out.contains(&n) {
            out.push(n);
        }
    }
}
fn list_2nd_neighbours(bb: &[BlobNBox], blob: u32, out: &mut Vec<u32>) {
    list_neighbours(bb, blob, out);
    for dir in 0..4 {
        let n = bb[blob as usize].neighbours[dir];
        if n != NIL {
            list_neighbours(bb, n, out);
        }
    }
}
fn list_3rd_neighbours(bb: &[BlobNBox], blob: u32, out: &mut Vec<u32>) {
    list_2nd_neighbours(bb, blob, out);
    for dir in 0..4 {
        let n = bb[blob as usize].neighbours[dir];
        if n != NIL {
            list_2nd_neighbours(bb, n, out);
        }
    }
}

/// `MutualUnusedVNeighbour`
fn mutual_unused_v_neighbour(bb: &[BlobNBox], blob: u32, dir: usize) -> u32 {
    let next = bb[blob as usize].neighbours[dir];
    if next == NIL || bb[next as usize].owner != NIL || bb[next as usize].uniquely_horizontal() {
        return NIL;
    }
    if bb[next as usize].neighbours[dir_other_way(dir)] == blob {
        return next;
    }
    NIL
}
/// `MutualUnusedHNeighbour`
fn mutual_unused_h_neighbour(bb: &[BlobNBox], blob: u32, dir: usize) -> u32 {
    let next = bb[blob as usize].neighbours[dir];
    if next == NIL || bb[next as usize].owner != NIL || bb[next as usize].uniquely_vertical() {
        return NIL;
    }
    if bb[next as usize].neighbours[dir_other_way(dir)] == blob {
        return next;
    }
    NIL
}

/// `AcceptableCJKMerge` -> (acceptable, x_gap, y_gap)
fn acceptable_cjk_merge(
    bbox: &TBox,
    nbox: &TBox,
    max_size: i32,
    max_dist: i32,
) -> (bool, i32, i32) {
    let x_gap = bbox.x_gap(nbox);
    let y_gap = bbox.y_gap(nbox);
    let merged = nbox.union(bbox);
    if x_gap <= max_dist
        && y_gap <= max_dist
        && merged.width() <= max_size
        && merged.height() <= max_size
    {
        let mut old_ratio = bbox.width() as f64 / bbox.height() as f64;
        if old_ratio < 1.0 {
            old_ratio = 1.0 / old_ratio;
        }
        let mut new_ratio = merged.width() as f64 / merged.height() as f64;
        if new_ratio < 1.0 {
            new_ratio = 1.0 / new_ratio;
        }
        if new_ratio <= old_ratio * K_CJK_ASPECT_RATIO_INCREASE {
            return (true, x_gap, y_gap);
        }
    }
    (false, x_gap, y_gap)
}

/// `CollectHorizVertBlobs`
fn collect_horiz_vert_blobs(
    h: &Heap,
    input: ListId,
    num_v: &mut i32,
    num_h: &mut i32,
    v: &mut Vec<u32>,
    hz: &mut Vec<u32>,
    n: &mut Vec<u32>,
) {
    for b in h.bbl.ids(input) {
        let bx = h.bb[b as usize].bx;
        let y_x = bx.height() as f32 / bx.width() as f32;
        let x_y = 1.0f32 / y_x;
        let ratio = if x_y > y_x { x_y } else { y_x };
        let ok_blob = ratio <= K_SIZE_RATIO_TO_REJECT;
        let blob = &h.bb[b as usize];
        if blob.uniquely_vertical() {
            *num_v += 1;
            if ok_blob {
                v.push(b);
            }
        } else if blob.uniquely_horizontal() {
            *num_h += 1;
            if ok_blob {
                hz.push(b);
            }
        } else if ok_blob {
            n.push(b);
        }
    }
}

/// `UpperQuartileCJKSize`
fn upper_quartile_cjk_size(h: &Heap, gridsize: i32, blobs: ListId) -> i32 {
    let mut sizes = Stats::new(0, gridsize * K_MAX_CJK_SIZE_RATIO - 1);
    for b in h.bbl.ids(blobs) {
        let bx = h.bb[b as usize].bx;
        let (width, height) = (bx.width(), bx.height());
        if width as f64 <= height as f64 * K_CJK_ASPECT_RATIO
            && (height as f64) < width as f64 * K_CJK_ASPECT_RATIO
        {
            sizes.add(height, 1);
        }
    }
    (sizes.ile(0.75) + 0.5) as i32
}

/// StrokeWidth (BlobGrid)
pub struct StrokeWidth {
    pub grid: BBGrid,
    pub grid_box: TBox,
    pub rerotation: FCoord,
}

impl StrokeWidth {
    pub fn new(gridsize: i32, bleft: ICoord, tright: ICoord) -> StrokeWidth {
        StrokeWidth {
            grid: BBGrid::new(gridsize, bleft, tright),
            grid_box: TBox::from_pts(bleft, tright),
            rerotation: FCoord::new(1.0, 0.0),
        }
    }
    fn gridsize(&self) -> i32 {
        self.grid.gridsize()
    }

    fn finding_vertical_only(&self, pageseg_mode: i32) -> bool {
        if self.rerotation.y == 0.0 {
            return pageseg_mode == psm::SINGLE_BLOCK_VERT_TEXT;
        }
        !psm::orientation_enabled(pageseg_mode) && pageseg_mode != psm::SINGLE_BLOCK_VERT_TEXT
    }
    fn finding_horizontal_only(&self, pageseg_mode: i32) -> bool {
        if self.rerotation.y == 0.0 {
            return !psm::orientation_enabled(pageseg_mode)
                && pageseg_mode != psm::SINGLE_BLOCK_VERT_TEXT;
        }
        pageseg_mode == psm::SINGLE_BLOCK_VERT_TEXT
    }

    fn next_full(&self, gs: &mut GridSearch, h: &Heap) -> u32 {
        gs.next_full_search(&self.grid, &|i| h.bb[i as usize].bx)
    }
    fn next_rect(&self, gs: &mut GridSearch, h: &Heap) -> u32 {
        gs.next_rect_search(&self.grid, &|i| h.bb[i as usize].bx)
    }
    fn insert(&mut self, h: &Heap, b: u32) {
        self.grid
            .insert_bbox(true, true, b, &|i| h.bb[i as usize].bx);
    }
    fn remove(&mut self, h: &Heap, b: u32) {
        self.grid.remove_bbox(b, &|i| h.bb[i as usize].bx);
    }
    /// All blobs in the grid (in full search order)
    fn all(&self, h: &Heap) -> Vec<u32> {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.grid);
        let mut v = Vec::new();
        loop {
            let b = self.next_full(&mut gs, h);
            if b == NIL {
                return v;
            }
            v.push(b);
        }
    }

    /// `SetNeighboursOnMediumBlobs(block)`
    pub fn set_neighbours_on_medium_blobs(&mut self, h: &mut Heap, tb: u32) {
        let blobs = h.to_blocks[tb as usize].blobs;
        insert_blob_list(&mut self.grid, h, blobs);
        self.set_neighbours_all(h, false, &h.bbl.ids(blobs));
        self.grid.clear();
    }

    /// `SetNeighbours(leaders, false, blob)` for each of `all` in order. The neighbour search only reads boxes,
    /// rules and stroke widths and each blob writes only its own neighbours (no line trap): searches in
    /// parallel, writes in order (same result).
    fn set_neighbours_all(&self, h: &mut Heap, leaders: bool, all: &[u32]) {
        let hr: &Heap = h;
        let found = super::par::map(all, 256, |&b| {
            std::array::from_fn::<_, 4, _>(|dir| self.good_neighbour(hr, dir, leaders, b))
        });
        for (&b, f) in all.iter().zip(found) {
            self.apply_neighbours(h, false, b, f);
        }
    }

    /// `FindTextlineDirectionAndFixBrokenCJK(pageseg_mode, cjk_merge, input_block)`
    pub fn find_textline_direction_and_fix_broken_cjk(
        &mut self,
        h: &mut Heap,
        pageseg_mode: i32,
        cjk_merge: bool,
        tb: u32,
    ) {
        self.insert_blobs(h, tb);
        while cjk_merge && self.fix_broken_cjk(h, tb) {}
        self.find_textline_flow_direction(h, pageseg_mode, false);
        self.grid.clear();
    }

    pub fn clear(&mut self) {
        self.grid.clear();
    }

    /// `TestVerticalTextDirection(find_vertical_text_ratio, block, osd_blobs)`
    pub fn test_vertical_text_direction(
        &mut self,
        h: &mut Heap,
        find_vertical_text_ratio: f64,
        tb: u32,
        osd_blobs: &mut Vec<u32>,
    ) -> bool {
        let (mut vertical_boxes, mut horizontal_boxes) = (0, 0);
        let (mut vb, mut hb, mut nb) = (Vec::new(), Vec::new(), Vec::new());
        let (blobs, large) = (
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].large_blobs,
        );
        collect_horiz_vert_blobs(
            h,
            blobs,
            &mut vertical_boxes,
            &mut horizontal_boxes,
            &mut vb,
            &mut hb,
            &mut nb,
        );
        collect_horiz_vert_blobs(
            h,
            large,
            &mut vertical_boxes,
            &mut horizontal_boxes,
            &mut vb,
            &mut hb,
            &mut nb,
        );
        if vertical_boxes == 0 && horizontal_boxes == 0 {
            // osd_it.add_list_after(&nondescript_blobs)
            osd_blobs.splice(0..0, nb);
            return false;
        }
        let min_vert_boxes =
            ((vertical_boxes + horizontal_boxes) as f64 * find_vertical_text_ratio) as i32;
        if vertical_boxes >= min_vert_boxes {
            osd_blobs.splice(0..0, vb);
            true
        } else {
            osd_blobs.splice(0..0, hb);
            false
        }
    }

    /// `CorrectForRotation(rotation, part_grid)`
    pub fn correct_for_rotation(
        &mut self,
        _h: &mut Heap,
        rerotation: FCoord,
        _ps: &mut Parts,
        part_grid: &mut PartGrid,
    ) {
        self.grid
            .init(part_grid.gridsize(), part_grid.bleft(), part_grid.tright());
        self.grid_box = TBox::from_pts(self.grid.bleft(), self.grid.tright());
        self.rerotation = FCoord::new(rerotation.x, -rerotation.y);
    }

    /// `FindLeaderPartitions(block, part_grid)`
    pub fn find_leader_partitions(
        &mut self,
        h: &mut Heap,
        tb: u32,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
    ) {
        self.grid.clear();
        let leader_parts = ps.new_list();
        self.find_leaders_and_mark_noise(h, tb, ps, leader_parts);
        let blobs = h.to_blocks[tb as usize].blobs;
        insert_blob_list(&mut self.grid, h, blobs);
        let mut it = ps.it(leader_parts);
        while !it.empty(&ps.l) {
            let part = it.extract(&mut ps.l);
            ps.claim_boxes(&mut h.bb, part);
            self.mark_leader_neighbours(h, ps, part, true);
            self.mark_leader_neighbours(h, ps, part, false);
            part_grid.insert(ps, true, true, part);
            it.forward(&ps.l);
        }
    }

    /// `RemoveLineResidue(big_part_list)`
    pub fn remove_line_residue(&mut self, h: &mut Heap, ps: &mut Parts, big_part_list: ListId) {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.grid);
        loop {
            let bbox = self.next_full(&mut gs, h);
            if bbox == NIL {
                break;
            }
            let bx = h.bb[bbox as usize].bx;
            if (bx.height() as f64) < bx.width() as f64 * K_LINE_RESIDUE_ASPECT_RATIO {
                continue;
            }
            let padding = bx.height() * K_LINE_RESIDUE_PAD_RATIO;
            let mut search_box = bx;
            search_box.pad(padding, padding);
            let mut rs = GridSearch::new();
            let mut max_height = 0;
            rs.start_rect_search(&self.grid, &search_box);
            loop {
                let n = self.next_rect(&mut rs, h);
                if n == NIL {
                    break;
                }
                if n == bbox {
                    continue;
                }
                let nh = h.bb[n as usize].bx.height();
                if nh > max_height {
                    max_height = nh;
                }
            }
            if (max_height as f64 * K_LINE_RESIDUE_SIZE_RATIO) < bx.height() as f64 {
                ps.make_big_partition(&mut h.bb, bbox, Some(big_part_list));
            }
        }
    }

    /// `GradeBlobsIntoPartitions(pageseg_mode, rerotation, block, nontext_pix, denorm, cjk_script,
    /// projection, diacritic_blobs, part_grid, big_parts)`
    pub fn grade_blobs_into_partitions(
        &mut self,
        h: &mut Heap,
        pageseg_mode: i32,
        rerotation: FCoord,
        tb: u32,
        nontext_pix: &super::pbits::PBits,
        denorm: &Denorm,
        cjk_script: bool,
        projection: &mut TextlineProjection,
        diacritic_blobs: Option<ListId>,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
        big_parts: ListId,
    ) {
        self.grid.clear();
        self.insert_blobs(h, tb);
        if cjk_script {
            self.fix_broken_cjk(h, tb);
        }
        self.find_textline_flow_direction(h, pageseg_mode, false);
        projection.construct_projection(h, tb, rerotation, nontext_pix);
        let (blobs, small, noise) = (
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].small_blobs,
            h.to_blocks[tb as usize].noise_blobs,
        );
        projection.move_non_textline_blobs(h, blobs, noise);
        projection.move_non_textline_blobs(h, small, noise);
        self.grid.clear();
        self.insert_blobs(h, tb);
        self.find_textline_flow_direction(h, pageseg_mode, true);
        let g = Grade {
            nontext: nontext_pix,
            proj: projection,
            denorm,
        };
        let noise = self.find_initial_partitions(
            h,
            &g,
            pageseg_mode,
            rerotation,
            true,
            tb,
            diacritic_blobs,
            ps,
            part_grid,
            big_parts,
        );
        if noise {
            self.grid.clear();
            self.insert_blobs(h, tb);
            self.find_textline_flow_direction(h, pageseg_mode, true);
            self.find_initial_partitions(
                h,
                &g,
                pageseg_mode,
                rerotation,
                false,
                tb,
                diacritic_blobs,
                ps,
                part_grid,
                big_parts,
            );
        }
    }

    /// `FindLeadersAndMarkNoise(block, leader_parts)`
    fn find_leaders_and_mark_noise(
        &mut self,
        h: &mut Heap,
        tb: u32,
        ps: &mut Parts,
        leader_parts: ListId,
    ) {
        let (blobs, small, noise) = (
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].small_blobs,
            h.to_blocks[tb as usize].noise_blobs,
        );
        insert_blob_list(&mut self.grid, h, small);
        insert_blob_list(&mut self.grid, h, noise);
        let mut gs = GridSearch::new();
        let all = self.all(h);
        self.set_neighbours_all(h, true, &all);
        let mut part_it = ps.it(leader_parts);
        gs.start_full_search(&self.grid);
        loop {
            let bbox = self.next_full(&mut gs, h);
            if bbox == NIL {
                break;
            }
            if h.bb[bbox as usize].flow == FlowType::None {
                if h.bb[bbox as usize].neighbours[BND_RIGHT] == NIL
                    && h.bb[bbox as usize].neighbours[BND_LEFT] == NIL
                {
                    continue;
                }
                let part = ps.new_part(RegionType::Unknown, ICoord::new(0, 1));
                let mut blob = bbox;
                while blob != NIL && h.bb[blob as usize].flow == FlowType::None {
                    ps.add_box(&h.bb, part, blob);
                    blob = h.bb[blob as usize].neighbours[BND_RIGHT];
                }
                blob = h.bb[bbox as usize].neighbours[BND_LEFT];
                while blob != NIL && h.bb[blob as usize].flow == FlowType::None {
                    ps.add_box(&h.bb, part, blob);
                    blob = h.bb[blob as usize].neighbours[BND_LEFT];
                }
                if ps.mark_as_leader_if_monospaced(&mut h.bb, part) {
                    part_it.add_after_then_move(&mut ps.l, part);
                } else {
                    ps.delete_part(part);
                }
            }
        }
        let mut blob_it = EIt::new(&h.bbl, blobs);
        let mut small_it = EIt::new(&h.bbl, small);
        small_it.mark_cycle_pt();
        while !small_it.cycled_list(&h.bbl) {
            let b = small_it.data();
            if h.bb[b as usize].flow != FlowType::Leader {
                if h.bb[b as usize].flow == FlowType::Neighbours {
                    h.bb[b as usize].flow = FlowType::None;
                }
                h.bb[b as usize].clear_neighbours();
                let e = small_it.extract(&mut h.bbl);
                blob_it.add_to_end(&mut h.bbl, e);
            }
            small_it.forward(&h.bbl);
        }
        let mut noise_it = EIt::new(&h.bbl, noise);
        noise_it.mark_cycle_pt();
        while !noise_it.cycled_list(&h.bbl) {
            let b = noise_it.data();
            if h.bb[b as usize].flow == FlowType::Leader || h.bb[b as usize].joined {
                let e = noise_it.extract(&mut h.bbl);
                small_it.add_to_end(&mut h.bbl, e);
            } else if h.bb[b as usize].flow == FlowType::Neighbours {
                h.bb[b as usize].flow = FlowType::None;
                h.bb[b as usize].clear_neighbours();
            }
            noise_it.forward(&h.bbl);
        }
        self.grid.clear();
    }

    /// `InsertBlobs(block)`: normal and large blobs
    fn insert_blobs(&mut self, h: &Heap, tb: u32) {
        let (blobs, large) = (
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].large_blobs,
        );
        insert_blob_list(&mut self.grid, h, blobs);
        insert_blob_list(&mut self.grid, h, large);
    }

    /// `MarkLeaderNeighbours(part, side)`; `left` = LR_LEFT
    fn mark_leader_neighbours(&self, h: &mut Heap, ps: &Parts, part: u32, left: bool) {
        let part_box = ps[part].bounding_box;
        let mut best_blob = NIL;
        let mut best_gap = 0;
        let mut bs = GridSearch::new();
        bs.start_side_search(
            &self.grid,
            if left { part_box.l } else { part_box.r },
            part_box.b,
            part_box.t,
        );
        loop {
            let blob = bs.next_side_search(&self.grid, left);
            if blob == NIL {
                break;
            }
            let blob_box = h.bb[blob as usize].bx;
            if !blob_box.y_overlap(&part_box) {
                continue;
            }
            let x_gap = blob_box.x_gap(&part_box);
            if x_gap > 2 * self.gridsize() {
                break;
            } else if best_blob == NIL || x_gap < best_gap {
                best_blob = blob;
                best_gap = x_gap;
            }
        }
        if best_blob != NIL {
            if left {
                h.bb[best_blob as usize].leader_on_right = true;
            } else {
                h.bb[best_blob as usize].leader_on_left = true;
            }
        }
    }

    /// `FixBrokenCJK(block)`
    fn fix_broken_cjk(&mut self, h: &mut Heap, tb: u32) -> bool {
        let blobs = h.to_blocks[tb as usize].blobs;
        let median_height = upper_quartile_cjk_size(h, self.gridsize(), blobs);
        let max_dist = (median_height as f64 * K_CJK_BROKEN_DISTANCE_FRACTION) as i32;
        let max_height = (median_height as f64 * K_CJK_ASPECT_RATIO) as i32;
        let mut num_fixed = 0;
        let non_empty = |h: &Heap, b: u32| {
            let c = h.bb[b as usize].cblob;
            c != NIL && !h.ols.links.empty(h.cblobs[c as usize].outlines)
        };
        for blob in h.bbl.ids(blobs) {
            if !non_empty(h, blob) {
                continue;
            }
            let mut bbox = h.bb[blob as usize].bx;
            let overlapped = self.accumulate_overlaps(h, blob, max_height, max_dist, &mut bbox);
            if !overlapped.is_empty() {
                if bbox.width() as f64 > bbox.height() as f64 * K_CJK_ASPECT_RATIO
                    || bbox.height() as f64 > bbox.width() as f64 * K_CJK_ASPECT_RATIO
                {
                    continue;
                }
                if overlapped.len() as i32 >= K_CJK_MAX_COMPONENTS {
                    continue;
                }
                let all_match = overlapped.iter().all(|&n| {
                    h.bb[blob as usize].matching_stroke_width(
                        &h.bb[n as usize],
                        K_STROKE_WIDTH_FRACTION_CJK,
                        K_STROKE_WIDTH_CJK,
                    )
                });
                if !all_match {
                    continue;
                }
                self.remove(h, blob);
                for &n in &overlapped {
                    self.remove(h, n);
                    h.bb[n as usize].region_type = RegionType::Noise;
                    h.really_merge(blob, n);
                    if self.rerotation.x != 1.0 || self.rerotation.y != 0.0 {
                        let r = self.rerotation;
                        h.rotate_box(blob, r);
                    }
                }
                self.insert(h, blob);
                num_fixed += 1;
            }
        }
        let mut num_remaining = 0;
        for blob in h.bbl.ids(blobs) {
            if non_empty(h, blob) {
                num_remaining += 1;
            }
        }
        h.to_block_delete_unowned_noise(tb);
        num_fixed as f64 > num_remaining as f64 * K_BROKEN_CJK_ITERATION_FRACTION
    }

    /// `AccumulateOverlaps(not_this, debug, max_size, max_dist, bbox, blobs)`
    fn accumulate_overlaps(
        &self,
        h: &Heap,
        not_this: u32,
        max_size: i32,
        max_dist: i32,
        bbox: &mut TBox,
    ) -> Vec<u32> {
        let mut nearests = [NIL; 4];
        let mut blobs: Vec<u32> = Vec::new();
        let x = (bbox.l + bbox.r) / 2;
        let y = (bbox.b + bbox.t) / 2;
        let mut rs = GridSearch::new();
        rs.start_rad_search(&self.grid, x, y, K_CJK_RADIUS);
        loop {
            let neighbour = rs.next_rad_search(&self.grid);
            if neighbour == NIL {
                break;
            }
            if neighbour == not_this {
                continue;
            }
            let nbox = h.bb[neighbour as usize].bx;
            let (ok, x_gap, y_gap) = acceptable_cjk_merge(bbox, &nbox, max_size, max_dist);
            if ok {
                bbox.add(&nbox);
                add_sorted_blob(&h.bb, &mut blobs, neighbour);
                let mut dir: i32 = 0;
                while dir < 4 {
                    let d = dir as usize;
                    if nearests[d] != NIL {
                        let nb = h.bb[nearests[d] as usize].bx;
                        if acceptable_cjk_merge(bbox, &nb, max_size, max_dist).0 {
                            bbox.add(&nb);
                            add_sorted_blob(&h.bb, &mut blobs, nearests[d]);
                            nearests[d] = NIL;
                            dir = -1;
                        }
                    }
                    dir += 1;
                }
            } else if x_gap < 0 && x_gap <= y_gap {
                let dir = if nbox.t > bbox.t {
                    BND_ABOVE
                } else {
                    BND_BELOW
                };
                if nearests[dir] == NIL || y_gap < bbox.y_gap(&h.bb[nearests[dir] as usize].bx) {
                    nearests[dir] = neighbour;
                }
            } else if y_gap < 0 && y_gap <= x_gap {
                let dir = if nbox.l > bbox.l { BND_RIGHT } else { BND_LEFT };
                if nearests[dir] == NIL || x_gap < bbox.x_gap(&h.bb[nearests[dir] as usize].bx) {
                    nearests[dir] = neighbour;
                }
            }
            if nearests.iter().all(|&n| n != NIL) {
                break;
            }
        }
        for &n in &nearests {
            if n == NIL {
                continue;
            }
            if bbox.overlap(&h.bb[n as usize].bx) {
                blobs.clear();
                return blobs;
            }
        }
        blobs
    }

    /// `FindTextlineFlowDirection(pageseg_mode, display_if_debugging)`
    fn find_textline_flow_direction(
        &mut self,
        h: &mut Heap,
        pageseg_mode: i32,
        activate_line_trap: bool,
    ) {
        let all = self.all(h);
        // C++ does a fresh full search on every pass; the order is identical because the grid does not change across these passes.
        // `display_if_debugging` is passed to SetNeighbours as `activate_line_trap` (as in Tesseract).
        // The neighbour search only reads boxes, rules and stroke widths (unchanged in this loop);
        // each blob writes only its own neighbours -> searches are parallel, writes are sequential (same result).
        let hr: &Heap = h;
        let found = super::par::map(&all, 256, |&b| {
            std::array::from_fn::<_, 4, _>(|dir| self.good_neighbour(hr, dir, false, b))
        });
        for (&b, f) in all.iter().zip(found) {
            self.apply_neighbours(h, activate_line_trap, b, f);
        }
        for &b in &all {
            self.simplify_obvious_neighbours(h, b);
        }
        if self.finding_vertical_only(pageseg_mode) {
            for &b in &all {
                h.bb[b as usize].vert_possible = true;
                h.bb[b as usize].horz_possible = false;
            }
        } else if self.finding_horizontal_only(pageseg_mode) {
            for &b in &all {
                h.bb[b as usize].vert_possible = false;
                h.bb[b as usize].horz_possible = true;
            }
        } else {
            // SetNeighbourFlows reads neighbour lists, boxes, leader flags and outlines and writes only the
            // blob's own vert/horz_possible: computed in parallel, written in order (same result)
            let hr: &Heap = h;
            let flows = super::par::map(&all, 256, |&b| self.neighbour_flows(hr, b));
            for (&b, f) in all.iter().zip(flows) {
                if let Some((v, hz)) = f {
                    h.bb[b as usize].vert_possible = v;
                    h.bb[b as usize].horz_possible = hz;
                }
            }
        }
        self.smooth_neighbour_types_pass(h, pageseg_mode, false, &all);
        self.smooth_neighbour_types_pass(h, pageseg_mode, true, &all);
        self.smooth_neighbour_types_pass(h, pageseg_mode, true, &all);
    }

    /// `SetNeighbours(leaders, activate_line_trap, blob)`
    fn set_neighbours(&self, h: &mut Heap, leaders: bool, activate_line_trap: bool, blob: u32) {
        let f = std::array::from_fn::<_, 4, _>(|dir| self.good_neighbour(h, dir, leaders, blob));
        self.apply_neighbours(h, activate_line_trap, blob, f);
    }

    /// The writing part of `SetNeighbours`: per direction (neighbour, is it good, line trap count).
    fn apply_neighbours(
        &self,
        h: &mut Heap,
        activate_line_trap: bool,
        blob: u32,
        f: [(u32, bool, i32); 4],
    ) {
        let mut line_trap_count = 0;
        for (dir, &(n, good, trap)) in f.iter().enumerate() {
            h.bb[blob as usize].set_neighbour(dir, n, good);
            line_trap_count += trap;
        }
        if line_trap_count > 0 && activate_line_trap {
            h.bb[blob as usize].clear_neighbours();
            let bx = h.bb[blob as usize].bx;
            h.bb[blob as usize].region_type = if bx.width() > bx.height() {
                RegionType::HLine
            } else {
                RegionType::VLine
            };
        }
    }

    /// `FindGoodNeighbour(dir, leaders, blob)`
    /// The reading part of `FindGoodNeighbour`: (best neighbour, is it good, line trap count).
    fn good_neighbour(&self, h: &Heap, dir: usize, leaders: bool, blob: u32) -> (u32, bool, i32) {
        let blob_box = h.bb[blob as usize].bx;
        let (top, bottom, left, right) = (blob_box.t, blob_box.b, blob_box.l, blob_box.r);
        let width = right - left;
        let height = top - bottom;
        let line_trap_max = width.max(height) / K_LINE_TRAP_LONGEST;
        let line_trap_min = width.min(height) * K_LINE_TRAP_SHORTEST;
        let mut line_trap_count = 0;
        let horiz = dir == BND_LEFT || dir == BND_RIGHT;
        let mut min_good_overlap = if horiz { height / 2 } else { width / 2 };
        let mut min_decent_overlap = if horiz { height / 3 } else { width / 3 };
        if leaders {
            min_good_overlap = 1;
            min_decent_overlap = 1;
        }
        let mut search_pad = (((width * height) as f64).sqrt() * K_NEIGHBOUR_SEARCH_FACTOR) as i32;
        if self.gridsize() > search_pad {
            search_pad = self.gridsize();
        }
        let mut search_box = blob_box;
        match dir {
            BND_LEFT => search_box.set_left(search_box.l - search_pad),
            BND_RIGHT => search_box.set_right(search_box.r + search_pad),
            BND_BELOW => search_box.set_bottom(search_box.b - search_pad),
            _ => search_box.set_top(search_box.t + search_pad),
        }
        let mut rs = GridSearch::new();
        rs.start_rect_search(&self.grid, &search_box);
        let mut best_neighbour = NIL;
        let mut best_goodness = 0.0f64;
        let mut best_is_good = false;
        let (lrule, rrule) = (
            h.bb[blob as usize].left_rule,
            h.bb[blob as usize].right_rule,
        );
        loop {
            let neighbour = self.next_rect(&mut rs, h);
            if neighbour == NIL {
                break;
            }
            let nbox = h.bb[neighbour as usize].bx;
            if neighbour == blob {
                continue;
            }
            let mid_x = (nbox.l + nbox.r) / 2;
            if mid_x < lrule || mid_x > rrule {
                continue;
            }
            let n_width = nbox.width();
            let n_height = nbox.height();
            if n_width.min(n_height) > line_trap_min && n_width.max(n_height) < line_trap_max {
                line_trap_count += 1;
            }
            if very_different_sizes(n_width.max(n_height), width.max(height))
                && ((horiz && different_sizes(n_height, height))
                    || (!horiz && different_sizes(n_width, width)))
            {
                continue;
            }
            let overlap;
            let perp_overlap;
            let mut gap;
            if horiz {
                overlap = nbox.t.min(top) - nbox.b.max(bottom);
                perp_overlap = if overlap == nbox.height() && nbox.width() > nbox.height() {
                    nbox.width()
                } else {
                    overlap
                };
                gap = if dir == BND_LEFT {
                    left - nbox.l
                } else {
                    nbox.r - right
                };
                if gap <= 0 {
                    continue;
                }
                gap -= n_width;
            } else {
                overlap = nbox.r.min(right) - nbox.l.max(left);
                perp_overlap = if overlap == nbox.width() && nbox.height() > nbox.width() {
                    nbox.height()
                } else {
                    overlap
                };
                gap = if dir == BND_BELOW {
                    bottom - nbox.b
                } else {
                    nbox.t - top
                };
                if gap <= 0 {
                    continue;
                }
                gap -= n_height;
            }
            if -gap > overlap {
                continue;
            }
            if perp_overlap < min_decent_overlap {
                continue;
            }
            let bad_sizes = different_sizes(height, n_height) && different_sizes(width, n_width);
            let is_good = overlap >= min_good_overlap
                && !bad_sizes
                && h.bb[blob as usize].matching_stroke_width(
                    &h.bb[neighbour as usize],
                    K_STROKE_WIDTH_FRACTION_TOLERANCE,
                    K_STROKE_WIDTH_TOLERANCE,
                );
            if gap < 1 {
                gap = 1;
            }
            let goodness = (1.0 + is_good as i32 as f64) * overlap as f64 / gap as f64;
            if goodness > best_goodness {
                best_neighbour = neighbour;
                best_goodness = goodness;
                best_is_good = is_good;
            }
        }
        (best_neighbour, best_is_good, line_trap_count)
    }

    /// `SetNeighbourFlows(blob)`
    fn set_neighbour_flows(&self, h: &mut Heap, blob: u32) {
        if let Some((v, hz)) = self.neighbour_flows(h, blob) {
            h.bb[blob as usize].vert_possible = v;
            h.bb[blob as usize].horz_possible = hz;
        }
    }

    /// The (vert_possible, horz_possible) `SetNeighbourFlows(blob)` assigns (None: unchanged).
    fn neighbour_flows(&self, h: &Heap, blob: u32) -> Option<(bool, bool)> {
        if let Some(f) = h.definite_individual_flow_of(blob) {
            return Some(f);
        }
        let mut neighbours = Vec::new();
        list_3rd_neighbours(&h.bb, blob, &mut neighbours);
        let mut pure_h_count = 0;
        let mut pure_v_count = 0;
        // CountNeighbourGaps
        if neighbours.len() as i32 > K_MOSTLY_ONE_DIR_RATIO {
            for &n in &neighbours {
                let (h_min, h_max, v_min, v_max) = h.min_max_gaps_clipped(n);
                let nb = &h.bb[n as usize];
                if h_max < v_min || nb.leader_on_left || nb.leader_on_right {
                    pure_h_count += 1;
                } else if v_max < h_min {
                    pure_v_count += 1;
                }
            }
        }
        if !neighbours.is_empty() {
            let (mut v, mut hz) = (true, true);
            if pure_h_count > 2 * pure_v_count {
                v = false;
            } else if pure_v_count > 2 * pure_h_count {
                hz = false;
            }
            Some((v, hz))
        } else {
            Some((false, false))
        }
    }

    /// `SimplifyObviousNeighbours(blob)`
    fn simplify_obvious_neighbours(&self, h: &mut Heap, blob: u32) {
        let b = &h.bb[blob as usize];
        let bx = b.bx;
        let asw = b.area_stroke_width;
        if (bx.width() as f32) > 3.0 * asw && (bx.height() as f32) > 3.0 * asw {
            if bx.width() > 4 * bx.height() {
                h.bb[blob as usize].set_neighbour(BND_ABOVE, NIL, false);
                h.bb[blob as usize].set_neighbour(BND_BELOW, NIL, false);
                return;
            }
            if bx.height() > 4 * bx.width() {
                h.bb[blob as usize].set_neighbour(BND_LEFT, NIL, false);
                h.bb[blob as usize].set_neighbour(BND_RIGHT, NIL, false);
                return;
            }
        }
        let margin = self.gridsize() / 2;
        let (h_min, h_max, v_min, v_max) = h.min_max_gaps_clipped(blob);
        let b = &mut h.bb[blob as usize];
        if (h_max + margin < v_min && h_max < margin / 2) || b.leader_on_left || b.leader_on_right {
            b.set_neighbour(BND_ABOVE, NIL, false);
            b.set_neighbour(BND_BELOW, NIL, false);
        } else if v_max + margin < h_min && v_max < margin / 2 {
            b.set_neighbour(BND_LEFT, NIL, false);
            b.set_neighbour(BND_RIGHT, NIL, false);
        }
    }

    /// `SmoothNeighbourTypes(pageseg_mode, reset_all, blob)`
    fn smooth_neighbour_types(&self, h: &mut Heap, pageseg_mode: i32, reset_all: bool, blob: u32) {
        if let Some((v, hz)) =
            self.smooth_types_decision(h, pageseg_mode, reset_all, blob, &mut Vec::new())
        {
            h.bb[blob as usize].vert_possible = v;
            h.bb[blob as usize].horz_possible = hz;
        }
    }

    /// The reading part of `SmoothNeighbourTypes`: the (vert_possible, horz_possible) it assigns (None:
    /// unchanged). `neighbours`: filled with the blobs whose flags were read (besides the blob itself).
    fn smooth_types_decision(
        &self,
        h: &Heap,
        pageseg_mode: i32,
        reset_all: bool,
        blob: u32,
        neighbours: &mut Vec<u32>,
    ) -> Option<(bool, bool)> {
        let b = &h.bb[blob as usize];
        if (b.vert_possible && b.horz_possible) || reset_all {
            neighbours.clear();
            list_2nd_neighbours(&h.bb, blob, neighbours);
            let mut pure_h_count = 0;
            let mut pure_v_count = 0;
            for &n in neighbours.iter() {
                if h.bb[n as usize].uniquely_horizontal() {
                    pure_h_count += 1;
                }
                if h.bb[n as usize].uniquely_vertical() {
                    pure_v_count += 1;
                }
            }
            if pure_h_count > pure_v_count && !self.finding_vertical_only(pageseg_mode) {
                return Some((false, true));
            } else if pure_v_count > pure_h_count && !self.finding_horizontal_only(pageseg_mode) {
                return Some((true, false));
            }
        }
        None
    }

    /// `SmoothNeighbourTypes` for each blob of `all` in order (a Gauss-Seidel pass). A blob's decision reads
    /// its own flags (changed only by its own step) and those of its 2nd neighbours (the neighbour links do
    /// not change here): decisions are computed in parallel on the starting state and recomputed in the
    /// ordered pass if a read blob's flags already changed in this pass (identical to the sequential pass).
    fn smooth_neighbour_types_pass(
        &self,
        h: &mut Heap,
        pageseg_mode: i32,
        reset_all: bool,
        all: &[u32],
    ) {
        let hr: &Heap = h;
        let pre = super::par::map(all, 256, |&b| {
            let mut reads = Vec::new();
            let d = self.smooth_types_decision(hr, pageseg_mode, reset_all, b, &mut reads);
            (d, reads)
        });
        let mut changed = super::bbgrid::IdSet::default();
        for (&b, (d, reads)) in all.iter().zip(pre) {
            let d = if !changed.is_empty() && reads.iter().any(|r| changed.contains(r)) {
                self.smooth_types_decision(h, pageseg_mode, reset_all, b, &mut Vec::new())
            } else {
                d
            };
            if let Some((v, hz)) = d {
                let x = &mut h.bb[b as usize];
                if x.vert_possible != v || x.horz_possible != hz {
                    x.vert_possible = v;
                    x.horz_possible = hz;
                    changed.insert(b);
                }
            }
        }
    }

    /// `FindInitialPartitions(...)`: true = PFR_NOISE
    fn find_initial_partitions(
        &mut self,
        h: &mut Heap,
        g: &Grade,
        pageseg_mode: i32,
        rerotation: FCoord,
        find_problems: bool,
        tb: u32,
        diacritic_blobs: Option<ListId>,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
        big_parts: ListId,
    ) -> bool {
        if !self.finding_horizontal_only(pageseg_mode) {
            self.find_vertical_text_chains(h, g, ps, part_grid);
        }
        if !self.finding_vertical_only(pageseg_mode) {
            self.find_horizontal_text_chains(h, g, ps, part_grid);
        }
        part_grid.split_overlapping_partitions(ps, &mut h.bb, big_parts);
        self.easy_merges(h, g, ps, part_grid);
        self.remove_large_unused_blobs(h, tb, ps, big_parts);
        let grid_box = TBox::from_pts(self.grid.bleft(), self.grid.tright());
        // nontext_map is unchanged: the total area table is built once for pixel counting
        let nontext_sat = super::colpartgrid::PixIntegral::new_bits(g.nontext);
        while part_grid.grid_smooth_neighbours(
            ps,
            &mut h.bb,
            FlowType::Chain,
            &nontext_sat,
            &grid_box,
            rerotation,
        ) {}
        while part_grid.grid_smooth_neighbours(
            ps,
            &mut h.bb,
            FlowType::Neighbours,
            &nontext_sat,
            &grid_box,
            rerotation,
        ) {}
        let pre_overlap = part_grid.compute_total_overlap(ps);
        self.test_diacritics(h, g, ps, part_grid, tb);
        self.merge_diacritics(h, ps, part_grid, tb);
        if find_problems
            && let Some(db) = diacritic_blobs
            && self.detect_and_remove_noise(h, ps, pre_overlap, &grid_box, tb, part_grid, db)
        {
            return true;
        }
        self.partition_remaining_blobs(h, g, pageseg_mode, ps, part_grid);
        part_grid.split_overlapping_partitions(ps, &mut h.bb, big_parts);
        self.easy_merges(h, g, ps, part_grid);
        while part_grid.grid_smooth_neighbours(
            ps,
            &mut h.bb,
            FlowType::Chain,
            &nontext_sat,
            &grid_box,
            rerotation,
        ) {}
        while part_grid.grid_smooth_neighbours(
            ps,
            &mut h.bb,
            FlowType::Neighbours,
            &nontext_sat,
            &grid_box,
            rerotation,
        ) {}
        while part_grid.grid_smooth_neighbours(
            ps,
            &mut h.bb,
            FlowType::StrongChain,
            &nontext_sat,
            &grid_box,
            rerotation,
        ) {}
        false
    }

    /// `DetectAndRemoveNoise(pre_overlap, grid_box, block, part_grid, diacritic_blobs)`
    fn detect_and_remove_noise(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        mut pre_overlap: i32,
        grid_box: &TBox,
        tb: u32,
        part_grid: &mut PartGrid,
        diacritic_blobs: ListId,
    ) -> bool {
        let (post_overlap, noise_grid) = compute_total_overlap_grid(part_grid, ps);
        if pre_overlap == 0 {
            pre_overlap = 1;
        }
        let mut diacritic_it = EIt::new(&h.bbl, diacritic_blobs);
        if let Some(mut noise_grid) = noise_grid {
            if post_overlap as f64 > pre_overlap as f64 * K_NOISE_OVERLAP_GROWTH_FACTOR
                && post_overlap as f64 > grid_box.area() as f64 * K_NOISE_OVERLAP_AREA_FACTOR
            {
                part_grid.delete_non_leader_parts(ps, &mut h.bb);
                let noise = h.to_blocks[tb as usize].noise_blobs;
                let mut blob_it = EIt::new(&h.bbl, noise);
                blob_it.mark_cycle_pt();
                while !blob_it.cycled_list(&h.bbl) {
                    let blob = blob_it.data();
                    h.bb[blob as usize].clear_neighbours();
                    if !h.bb[blob as usize].is_diacritic() || h.bb[blob as usize].owner != NIL {
                        blob_it.forward(&h.bbl);
                        continue;
                    }
                    let mut search_box = h.bb[blob as usize].bx;
                    search_box.pad(self.gridsize(), self.gridsize());
                    let mut rs = GridSearch::new();
                    rs.start_rect_search(&noise_grid.g, &search_box);
                    let part = noise_grid.next_rect(&mut rs, ps);
                    if part != NIL {
                        h.bb[blob as usize].owns_cblob = true;
                        h.compute_bounding_box(blob);
                        let e = blob_it.extract(&mut h.bbl);
                        diacritic_it.add_after_then_move(&mut h.bbl, e);
                    }
                    blob_it.forward(&h.bbl);
                }
                noise_grid.delete_parts(ps, &mut h.bb);
                return true;
            }
            noise_grid.delete_parts(ps, &mut h.bb);
        }
        false
    }

    /// `FindVerticalTextChains(part_grid)`
    fn find_vertical_text_chains(
        &mut self,
        h: &mut Heap,
        g: &Grade,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
    ) {
        let pageseg_mode = if self.rerotation.y == 0.0 {
            psm::SINGLE_BLOCK_VERT_TEXT
        } else {
            psm::SINGLE_COLUMN
        };
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.grid);
        loop {
            let bbox = self.next_full(&mut gs, h);
            if bbox == NIL {
                break;
            }
            if h.bb[bbox as usize].owner == NIL && h.bb[bbox as usize].uniquely_vertical() {
                let mut blob = mutual_unused_v_neighbour(&h.bb, bbox, BND_ABOVE);
                if blob == NIL {
                    continue;
                }
                let part = ps.new_part(RegionType::VertText, ICoord::new(0, 1));
                ps.add_box(&h.bb, part, bbox);
                while blob != NIL {
                    ps.add_box(&h.bb, part, blob);
                    blob = mutual_unused_v_neighbour(&h.bb, blob, BND_ABOVE);
                }
                blob = mutual_unused_v_neighbour(&h.bb, bbox, BND_BELOW);
                while blob != NIL {
                    ps.add_box(&h.bb, part, blob);
                    blob = mutual_unused_v_neighbour(&h.bb, blob, BND_BELOW);
                }
                self.complete_partition(h, g, pageseg_mode, ps, part, part_grid);
            }
        }
    }

    /// `FindHorizontalTextChains(part_grid)`
    fn find_horizontal_text_chains(
        &mut self,
        h: &mut Heap,
        g: &Grade,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
    ) {
        let pageseg_mode = if self.rerotation.y == 0.0 {
            psm::SINGLE_COLUMN
        } else {
            psm::SINGLE_BLOCK_VERT_TEXT
        };
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.grid);
        loop {
            let bbox = self.next_full(&mut gs, h);
            if bbox == NIL {
                break;
            }
            if h.bb[bbox as usize].owner == NIL && h.bb[bbox as usize].uniquely_horizontal() {
                let mut blob = mutual_unused_h_neighbour(&h.bb, bbox, BND_RIGHT);
                if blob == NIL {
                    continue;
                }
                let part = ps.new_part(RegionType::Text, ICoord::new(0, 1));
                ps.add_box(&h.bb, part, bbox);
                while blob != NIL {
                    ps.add_box(&h.bb, part, blob);
                    blob = mutual_unused_h_neighbour(&h.bb, blob, BND_RIGHT);
                }
                blob = mutual_unused_h_neighbour(&h.bb, bbox, BND_LEFT);
                while blob != NIL {
                    ps.add_box(&h.bb, part, blob);
                    // Tesseract bug preserved: the leftward V neighbour is used
                    blob = mutual_unused_v_neighbour(&h.bb, blob, BND_LEFT);
                }
                self.complete_partition(h, g, pageseg_mode, ps, part, part_grid);
            }
        }
    }

    /// `TestDiacritics(part_grid, block)`
    fn test_diacritics(
        &mut self,
        h: &mut Heap,
        g: &Grade,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
        tb: u32,
    ) {
        let (blobs, noise) = (
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].noise_blobs,
        );
        let mut small_grid = BBGrid::new(self.gridsize(), self.grid.bleft(), self.grid.tright());
        insert_blob_list(&mut small_grid, h, noise);
        insert_blob_list(&mut small_grid, h, blobs);
        let mut small_it = EIt::new(&h.bbl, noise);
        // DiacriticBlob on the noise blobs: each call reads boxes, owners, flows and region types (not
        // changed here) and writes only the blob's own diacritic box / base character -> evaluated in
        // parallel, applied in list order (same result)
        let cands: Vec<u32> = h
            .bbl
            .ids(noise)
            .into_iter()
            .filter(|&b| h.bb[b as usize].owner == NIL && !h.bb[b as usize].is_diacritic())
            .collect();
        let hr: &Heap = h;
        let found = super::par::map(&cands, 64, |&b| {
            self.diacritic_of(hr, g, ps, &small_grid, b)
        });
        for (&b, f) in cands.iter().zip(found) {
            if let Some((bx, base)) = f {
                h.bb[b as usize].set_diacritic_box(bx);
                h.bb[b as usize].base_char_blob = base;
            }
        }
        // the iterator ends where the C++ loop leaves it (used below for add_to_end)
        small_it.mark_cycle_pt();
        while !small_it.cycled_list(&h.bbl) {
            small_it.forward(&h.bbl);
        }
        let mut blob_it = EIt::new(&h.bbl, blobs);
        blob_it.mark_cycle_pt();
        while !blob_it.cycled_list(&h.bbl) {
            let blob = blob_it.data();
            if h.bb[blob as usize].is_diacritic() {
                let e = blob_it.extract(&mut h.bbl);
                small_it.add_to_end(&mut h.bbl, e);
                blob_it.forward(&h.bbl);
                continue;
            }
            let part = h.bb[blob as usize].owner;
            if part == NIL && self.diacritic_blob(h, g, ps, &small_grid, blob) {
                self.remove(h, blob);
                let e = blob_it.extract(&mut h.bbl);
                small_it.add_to_end(&mut h.bbl, e);
            } else if part != NIL && !ps[part].block_owned && ps.boxes_count(part) < 3 {
                let boxes = ps.boxes(part);
                let mut all = true;
                for &b in &boxes {
                    if !self.diacritic_blob(h, g, ps, &small_grid, b) {
                        all = false;
                        break;
                    }
                }
                if all {
                    let bl = ps[part].boxes;
                    let mut box_it = ps.cl.it(bl);
                    while !box_it.empty(&ps.cl.l) {
                        let b = ps.cl.extract(&mut box_it);
                        h.bb[b as usize].owner = NIL;
                        box_it.forward(&ps.cl.l);
                        self.remove(h, b);
                    }
                    let e = blob_it.extract(&mut h.bbl);
                    small_it.add_to_end(&mut h.bbl, e);
                    part_grid.remove(ps, part);
                    ps.delete_part(part);
                }
            }
            blob_it.forward(&h.bbl);
        }
    }

    /// `DiacriticBlob(small_grid, blob)`
    fn diacritic_blob(
        &self,
        h: &mut Heap,
        g: &Grade,
        ps: &Parts,
        small_grid: &BBGrid,
        blob: u32,
    ) -> bool {
        match self.diacritic_of(h, g, ps, small_grid, blob) {
            Some((bx, base)) => {
                h.bb[blob as usize].set_diacritic_box(bx);
                h.bb[blob as usize].base_char_blob = base;
                true
            }
            None => false,
        }
    }

    /// The reading part of `DiacriticBlob`: Some((diacritic box, base character blob)) if the blob is a diacritic.
    fn diacritic_of(
        &self,
        h: &Heap,
        g: &Grade,
        ps: &Parts,
        small_grid: &BBGrid,
        blob: u32,
    ) -> Option<(TBox, u32)> {
        let rt = h.bb[blob as usize].region_type;
        if unmergeable_type(rt) || rt == RegionType::VertText {
            return None;
        }
        let small_box = h.bb[blob as usize].bx;
        let height = small_box.height();
        let mut best_x_overlap = NIL;
        let mut best_y_overlap = NIL;
        let mut best_total_dist = 0;
        let mut best_y_gap = 0;
        let mut best_xbox = TBox::NULL;
        let mut search_box = small_box;
        let x_pad = int_cast_rounded(self.gridsize() as f64 * K_DIACRITIC_X_PAD_RATIO);
        let y_pad = int_cast_rounded(self.gridsize() as f64 * K_DIACRITIC_Y_PAD_RATIO);
        search_box.pad(x_pad, y_pad);
        let mut rs = GridSearch::new();
        rs.set_unique_mode(true);
        let min_height = (height as f64 * K_MIN_DIACRITIC_SIZE_RATIO) as i32;
        rs.start_rect_search(&self.grid, &search_box);
        let blob_owner = h.bb[blob as usize].owner;
        loop {
            let neighbour = self.next_rect(&mut rs, h);
            if neighbour == NIL {
                break;
            }
            let nbb = &h.bb[neighbour as usize];
            if unmergeable_type(nbb.region_type) || neighbour == blob || nbb.owner == blob_owner {
                continue;
            }
            let mut nbox = nbb.bx;
            if nbb.owner == NIL
                || ps[nbb.owner].is_vertical_type()
                || (nbb.flow != FlowType::Chain && nbb.flow != FlowType::StrongChain)
            {
                continue;
            }
            if nbox.height() < min_height {
                continue;
            }
            let x_gap = small_box.x_gap(&nbox);
            let total_distance =
                g.proj
                    .distance_of_box_from_box(&small_box, &nbox, true, Some(g.denorm));
            if total_distance as f64
                > ps[nbb.owner].median_height as f64 * K_MAX_DIACRITIC_DISTANCE_RATIO
            {
                continue;
            }
            if x_gap <= 0 {
                let left = small_box.l - small_box.width();
                let right = small_box.r + small_box.width();
                nbox = h.bounds_within_limits(neighbour, left, right);
                let y_gap = small_box.y_gap(&nbox);
                if best_x_overlap == NIL || y_gap < best_y_gap {
                    best_x_overlap = neighbour;
                    best_xbox = nbox;
                    best_y_gap = y_gap;
                }
            } else if h.bb[blob as usize].confirm_no_tab_violation(&h.bb[neighbour as usize])
                && (best_y_overlap == NIL || total_distance < best_total_dist)
            {
                best_y_overlap = neighbour;
                best_total_dist = total_distance;
            }
        }
        if best_x_overlap != NIL
            && (best_y_overlap == NIL
                || best_xbox.major_y_overlap(&h.bb[best_y_overlap as usize].bx))
        {
            return Some((best_xbox, best_x_overlap));
        }
        if best_y_overlap != NIL {
            let yb = h.bb[best_y_overlap as usize].bx;
            if diacritic_x_gap_filled(h, small_grid, &small_box, &yb)
                && self.no_noise_in_between(g, &small_box, &yb)
            {
                return Some((yb, best_y_overlap));
            }
        }
        None
    }

    /// `MergeDiacritics(block, part_grid)`
    fn merge_diacritics(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
        tb: u32,
    ) {
        let noise = h.to_blocks[tb as usize].noise_blobs;
        for blob in h.bbl.ids(noise) {
            let base = h.bb[blob as usize].base_char_blob;
            if base != NIL {
                let part = h.bb[base as usize].owner;
                if part != NIL
                    && !ps[part].block_owned
                    && h.bb[blob as usize].owner == NIL
                    && h.bb[blob as usize].is_diacritic()
                {
                    part_grid.remove(ps, part);
                    ps.add_box(&h.bb, part, blob);
                    let (bt, fl) = (ps[part].blob_type, ps[part].flow);
                    let b = &mut h.bb[blob as usize];
                    b.region_type = bt;
                    b.flow = fl;
                    b.owner = part;
                    part_grid.insert(ps, true, true, part);
                }
                h.bb[blob as usize].base_char_blob = NIL;
            }
        }
    }

    /// `RemoveLargeUnusedBlobs(block, big_parts)`
    fn remove_large_unused_blobs(
        &mut self,
        h: &mut Heap,
        tb: u32,
        ps: &mut Parts,
        big_parts: ListId,
    ) {
        let large = h.to_blocks[tb as usize].large_blobs;
        for blob in h.bbl.ids(large) {
            if h.bb[blob as usize].owner == NIL {
                ps.make_big_partition(&mut h.bb, blob, Some(big_parts));
            }
        }
    }

    /// `PartitionRemainingBlobs(pageseg_mode, part_grid)`
    fn partition_remaining_blobs(
        &mut self,
        h: &mut Heap,
        g: &Grade,
        pageseg_mode: i32,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
    ) {
        let mut gs = GridSearch::new();
        let (mut prev_grid_x, mut prev_grid_y) = (-1, -1);
        let mut cell_list: Vec<u32> = Vec::new();
        let mut cell_all_noise = true;
        gs.start_full_search(&self.grid);
        loop {
            let bbox = self.next_full(&mut gs, h);
            if bbox == NIL {
                break;
            }
            let (gx, gy) = (gs.grid_x(), gs.grid_y());
            if gx != prev_grid_x || gy != prev_grid_y {
                self.make_partitions_from_cell_list(
                    h,
                    g,
                    pageseg_mode,
                    cell_all_noise,
                    ps,
                    part_grid,
                    &mut cell_list,
                );
                prev_grid_x = gx;
                prev_grid_y = gy;
                cell_all_noise = true;
            }
            if h.bb[bbox as usize].owner == NIL {
                cell_list.push(bbox);
                if h.bb[bbox as usize].flow != FlowType::NonText {
                    cell_all_noise = false;
                }
            } else {
                cell_all_noise = false;
            }
        }
        self.make_partitions_from_cell_list(
            h,
            g,
            pageseg_mode,
            cell_all_noise,
            ps,
            part_grid,
            &mut cell_list,
        );
    }

    /// `MakePartitionsFromCellList(pageseg_mode, combine, part_grid, cell_list)`
    fn make_partitions_from_cell_list(
        &mut self,
        h: &mut Heap,
        g: &Grade,
        pageseg_mode: i32,
        combine: bool,
        ps: &mut Parts,
        part_grid: &mut PartGrid,
        cell_list: &mut Vec<u32>,
    ) {
        if cell_list.is_empty() {
            return;
        }
        if combine {
            let first = cell_list[0];
            let part = ps.new_part(h.bb[first as usize].region_type, ICoord::new(0, 1));
            ps.add_box(&h.bb, part, first);
            ps[part].flow = h.bb[first as usize].flow;
            for &b in &cell_list[1..] {
                ps.add_box(&h.bb, part, b);
            }
            cell_list.clear();
            self.complete_partition(h, g, pageseg_mode, ps, part, part_grid);
        } else {
            let cells = std::mem::take(cell_list);
            for bbox in cells {
                let part = ps.new_part(h.bb[bbox as usize].region_type, ICoord::new(0, 1));
                ps[part].flow = h.bb[bbox as usize].flow;
                ps.add_box(&h.bb, part, bbox);
                self.complete_partition(h, g, pageseg_mode, ps, part, part_grid);
            }
        }
    }

    /// `CompletePartition(pageseg_mode, part, part_grid)`
    fn complete_partition(
        &self,
        h: &mut Heap,
        g: &Grade,
        pageseg_mode: i32,
        ps: &mut Parts,
        part: u32,
        part_grid: &mut PartGrid,
    ) {
        ps.compute_limits(&h.bb, part);
        let mut value = g.proj.evaluate_col_partition(ps, part, Some(g.denorm));
        if value > 0 && self.finding_vertical_only(pageseg_mode) {
            value = if ps.boxes_count(part) == 1 { 0 } else { -2 };
        } else if value < 0 && self.finding_horizontal_only(pageseg_mode) {
            value = if ps.boxes_count(part) == 1 { 0 } else { 2 };
        }
        ps.set_region_and_flow_types_from_projection_value(&mut h.bb, part, value);
        ps.claim_boxes(&mut h.bb, part);
        part_grid.insert(ps, true, true, part);
    }

    /// `EasyMerges(part_grid)`: `Merges` via OrientationSearchBox + ConfirmEasyMerge
    fn easy_merges(&self, h: &mut Heap, g: &Grade, ps: &mut Parts, part_grid: &mut PartGrid) {
        let mut box_cb = |ps: &Parts, part: u32, bx: &mut TBox| {
            // OrientationSearchBox
            if ps[part].is_vertical_type() {
                let (t, b, w) = (bx.t, bx.b, bx.width());
                bx.set_top(t + w);
                bx.set_bottom(b - w);
            } else {
                let (l, r, hh) = (bx.l, bx.r, bx.height());
                bx.set_left(l - hh);
                bx.set_right(r + hh);
            }
            true
        };
        let grid_box = self.grid_box;
        let rerot = self.rerotation;
        let nontext = g.nontext;
        let confirm = |ps: &Parts, bb: &[BlobNBox], p1: u32, p2: u32| -> bool {
            let (a, b) = (&ps[p1], &ps[p2]);
            assert!(!ps.is_empty(p1) && !ps.is_empty(p2));
            if (a.flow == FlowType::NonText && b.flow >= FlowType::Chain)
                || (a.flow >= FlowType::Chain && b.flow == FlowType::NonText)
            {
                return false;
            }
            if (a.is_vertical_type() || b.is_vertical_type())
                && a.h_core_overlap(b) <= 0
                && ((!ps.is_singleton(p1) && !ps.is_singleton(p2))
                    || !a.bounding_box.major_overlap(&b.bounding_box))
            {
                return false;
            }
            if (a.is_horizontal_type() || b.is_horizontal_type())
                && a.v_core_overlap(b) <= 0
                && ((!ps.is_singleton(p1) && !ps.is_singleton(p2))
                    || (!a.bounding_box.major_overlap(&b.bounding_box)
                        && !ps.ok_diacritic_merge(bb, p1, p2)
                        && !ps.ok_diacritic_merge(bb, p2, p1)))
            {
                return false;
            }
            if !ps.confirm_no_tab_violation(bb, p1, p2) {
                return false;
            }
            if a.flow <= FlowType::NonText && b.flow <= FlowType::NonText {
                return true;
            }
            blank_image_in_between(&a.bounding_box, &b.bounding_box, &grid_box, rerot, nontext)
        };
        part_grid.merges(ps, &mut h.bb, &mut box_cb, Some(&confirm));
    }

    /// `NoNoiseInBetween(box1, box2)`
    fn no_noise_in_between(&self, g: &Grade, box1: &TBox, box2: &TBox) -> bool {
        blank_image_in_between(box1, box2, &self.grid_box, self.rerotation, g.nontext)
    }
}

/// `DiacriticXGapFilled(grid, diacritic_box, base_box)`
fn diacritic_x_gap_filled(h: &Heap, grid: &BBGrid, diacritic_box: &TBox, base_box: &TBox) -> bool {
    let max_gap =
        int_cast_rounded(base_box.height() as f64 * K_MAX_DIACRITIC_GAP_TO_BASE_CHAR_HEIGHT);
    let mut occupied_box = *base_box;
    loop {
        let diacritic_gap = diacritic_box.x_gap(&occupied_box);
        if diacritic_gap <= max_gap {
            return true;
        }
        let mut search_box = occupied_box;
        if diacritic_box.l > search_box.r {
            search_box.set_left(search_box.r);
            let l = search_box.l;
            search_box.set_right(l + max_gap);
        } else {
            search_box.set_right(search_box.l);
            let l = search_box.l;
            search_box.set_left(l - max_gap);
        }
        let mut rs = GridSearch::new();
        rs.start_rect_search(grid, &search_box);
        let mut found = false;
        loop {
            let n = rs.next_rect_search(grid, &|i| h.bb[i as usize].bx);
            if n == NIL {
                break;
            }
            let nbox = h.bb[n as usize].bx;
            if nbox.x_gap(diacritic_box) < diacritic_gap {
                if nbox.l < occupied_box.l {
                    occupied_box.set_left(nbox.l);
                }
                if nbox.r > occupied_box.r {
                    occupied_box.set_right(nbox.r);
                }
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
}

/// `ColPartitionGrid::ComputeTotalOverlap(&overlap_grid)`: total overlap and (if any) a grid containing
/// shallow copies of the overlapping partitions
fn compute_total_overlap_grid(pg: &PartGrid, ps: &mut Parts) -> (i32, Option<PartGrid>) {
    let mut total_overlap = 0;
    let mut overlap_grid: Option<PartGrid> = None;
    for part in pg.all_parts(ps) {
        let part_box = ps[part].bounding_box;
        let neighbors = pg.find_overlapping_partitions(ps, &part_box, part);
        let mut any_part_overlap = false;
        for n in neighbors {
            let overlap = ps[n].bounding_box.intersection(&part_box).area();
            if overlap > 0 {
                if overlap_grid.is_none() {
                    overlap_grid = Some(PartGrid::new(pg.gridsize(), pg.bleft(), pg.tright()));
                }
                let og = overlap_grid.as_mut().unwrap();
                let c = ps.shallow_copy(n);
                og.insert(ps, true, true, c);
                if !any_part_overlap {
                    let c = ps.shallow_copy(part);
                    og.insert(ps, true, true, c);
                }
            }
            any_part_overlap = true;
            total_overlap += overlap;
        }
    }
    (total_overlap, overlap_grid)
}
