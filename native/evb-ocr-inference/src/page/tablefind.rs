// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/tablefind.cpp
//   (C) Copyright 2009, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! tablefind.cpp port: TableFinder (finds table regions and merges the parts into PT_TABLE blocks)
//! and ColSegment.
//!
//! The table finder's own part copies (ShallowCopy / CopyButDontOwnBlobs) are kept in the main `Parts`
//! arena; the ColSegments live in the `TableFinder::segs` arena (ColSegment_LIST membership via `seg_links`).
//! Since `textord_tablefind_recognize_tables` = false there is no table recognizer (tablerecog);
//! the display/debug code was dropped.
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::bbgrid::{BBGrid, GridSearch};
use super::blobbox::{FlowType, Heap, RegionType};
use super::colpart::Parts;
use super::colpartgrid::PartGrid;
use super::colpartset::Sets;
use super::elist::{EIt, Links, ListId, NIL};
use super::geom::{ICoord, Stats, TBox};
use super::ocr::PolyType;

const K_MAX_VERTICAL_SPACING: i32 = 500;
const K_MAX_BLOB_WIDTH: i32 = 500;
const K_SPLIT_PARTITION_SIZE: f64 = 2.0;
const K_ALLOW_TEXT_HEIGHT: f64 = 0.5;
const K_ALLOW_TEXT_WIDTH: f64 = 0.6;
const K_ALLOW_TEXT_AREA: f64 = 0.8;
const K_ALLOW_BLOB_HEIGHT: f64 = 0.3;
const K_ALLOW_BLOB_WIDTH: f64 = 0.4;
const K_ALLOW_BLOB_AREA: f64 = 0.05;
const K_MIN_BOXES_IN_TEXT_PARTITION: i32 = 10;
const K_MAX_BOXES_IN_DATA_PARTITION: i32 = 20;
const K_MAX_GAP_IN_TEXT_PARTITION: f64 = 4.0;
const K_MIN_MAX_GAP_IN_TEXT_PARTITION: f64 = 0.5;
const K_MAX_BLOB_OVERLAP_FACTOR: f64 = 4.0;
const K_MAX_TABLE_CELL_XHEIGHT: f64 = 2.0;
const K_MAX_COLUMN_HEADER_DISTANCE: i32 = 4;
const K_TABLE_COLUMN_THRESHOLD: f64 = 3.0;
const K_MIN_OVERLAP_WITH_TABLE: f64 = 0.6;
const K_SIDE_SPACE_MARGIN: i32 = 10;
const K_SMALL_TABLE_PROJECTION_THRESHOLD: f64 = 0.35;
const K_LARGE_TABLE_PROJECTION_THRESHOLD: f64 = 0.45;
const K_LARGE_TABLE_ROW_COUNT: i32 = 6;
const K_MIN_ROWS_IN_TABLE: i32 = 3;
const K_ADJACENT_LEADER_SEARCH_PADDING: i32 = 2;
const K_PARAGRAPH_ENDING_PREVIOUS_LINE_RATIO: f64 = 1.3;
const K_MAX_PARAGRAPH_ENDING_LEFT_SPACE_MULTIPLE: f64 = 3.0;
const K_MIN_PARAGRAPH_ENDING_TEXT_TO_WHITESPACE_RATIO: f64 = 3.0;
const K_MAX_X_PROJECTION_GAP_FACTOR: f64 = 2.0;
const K_STROKE_WIDTH_FRACTIONAL_TOLERANCE: f64 = 0.25;
const K_STROKE_WIDTH_CONSTANT_TOLERANCE: f64 = 2.0;

/// ColSegType
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColSegType {
    Unknown,
    Text,
    Table,
    Mixed,
}

/// ColSegment
#[derive(Clone, Debug)]
pub struct ColSegment {
    pub alive: bool,
    pub bx: TBox,
    pub num_table_cells: i32,
    pub num_text_cells: i32,
    pub type_: ColSegType,
}

impl ColSegment {
    /// `InsertBox`
    pub fn insert_box(&mut self, other: &TBox) {
        self.bx = self.bx.bounding_union(other);
    }
    /// `set_type`
    pub fn set_type(&mut self) {
        self.type_ = if self.num_table_cells as f64
            > K_TABLE_COLUMN_THRESHOLD * self.num_text_cells as f64
        {
            ColSegType::Table
        } else if self.num_text_cells > self.num_table_cells {
            ColSegType::Text
        } else {
            ColSegType::Mixed
        };
    }
}

/// TableFinder
pub struct TableFinder {
    pub resolution: i32,
    pub global_median_xheight: i32,
    pub global_median_blob_width: i32,
    pub global_median_ledding: i32,
    pub clean_part_grid: PartGrid,
    pub leader_and_ruling_grid: PartGrid,
    pub fragmented_text_grid: PartGrid,
    pub col_seg_grid: BBGrid,
    pub table_grid: BBGrid,
    pub left_to_right_language: bool,
    /// ColSegment arena and ColSegment_LIST links
    pub segs: Vec<ColSegment>,
    pub seg_links: Links,
}

impl Default for TableFinder {
    fn default() -> Self {
        TableFinder::new()
    }
}

impl TableFinder {
    pub fn new() -> TableFinder {
        TableFinder {
            resolution: 0,
            global_median_xheight: 0,
            global_median_blob_width: 0,
            global_median_ledding: 0,
            clean_part_grid: PartGrid::default(),
            leader_and_ruling_grid: PartGrid::default(),
            fragmented_text_grid: PartGrid::default(),
            col_seg_grid: BBGrid::default(),
            table_grid: BBGrid::default(),
            left_to_right_language: true,
            segs: Vec::new(),
            seg_links: Links::new(false),
        }
    }
    pub fn init(&mut self, gridsize: i32, bleft: ICoord, tright: ICoord) {
        self.clean_part_grid.init(gridsize, bleft, tright);
        self.leader_and_ruling_grid.init(gridsize, bleft, tright);
        self.fragmented_text_grid.init(gridsize, bleft, tright);
        self.col_seg_grid.init(gridsize, bleft, tright);
        self.table_grid.init(gridsize, bleft, tright);
    }
    pub fn set_resolution(&mut self, resolution: i32) {
        self.resolution = resolution;
    }
    pub fn set_left_to_right_language(&mut self, order: bool) {
        self.left_to_right_language = order;
    }

    fn gridsize(&self) -> i32 {
        self.clean_part_grid.gridsize()
    }
    fn gridheight(&self) -> i32 {
        self.clean_part_grid.gridheight()
    }
    fn bleft(&self) -> ICoord {
        self.clean_part_grid.bleft()
    }
    fn tright(&self) -> ICoord {
        self.clean_part_grid.tright()
    }

    /// `new ColSegment()` (+ InsertBox)
    fn new_seg(&mut self, bx: &TBox) -> u32 {
        let mut s = ColSegment {
            alive: true,
            bx: TBox::NULL,
            num_table_cells: 0,
            num_text_cells: 0,
            type_: ColSegType::Unknown,
        };
        s.insert_box(bx);
        self.segs.push(s);
        let id = self.seg_links.add_elem();
        debug_assert_eq!(id as usize, self.segs.len() - 1);
        id
    }

    /// `InsertCleanPartitions(grid)`
    pub fn insert_clean_partitions(&mut self, h: &mut Heap, ps: &mut Parts, grid: &mut PartGrid) {
        self.set_global_spacings(h, ps, grid, false);
        let mut gs = GridSearch::new();
        gs.set_unique_mode(true);
        gs.start_full_search(&grid.g);
        loop {
            let part = grid.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if ps[part].blob_type == RegionType::Noise || ps[part].bounding_box.area() <= 0 {
                continue;
            }
            let clean_part = ps.shallow_copy(part);
            let mut leader_part = NIL;
            if ps[part].is_line_type() {
                self.leader_and_ruling_grid
                    .insert(ps, true, true, clean_part);
                continue;
            }
            if !ps[part].is_text_type() {
                self.clean_part_grid.insert(ps, true, true, clean_part);
                continue;
            }
            for pblob in ps.boxes(part) {
                if !self.allow_blob(&h.bb[pblob as usize].bx) {
                    continue;
                }
                if h.bb[pblob as usize].flow == FlowType::Leader {
                    if leader_part == NIL {
                        leader_part = ps.shallow_copy(part);
                        ps[leader_part].flow = FlowType::Leader;
                    }
                    ps.add_box(&h.bb, leader_part, pblob);
                } else if h.bb[pblob as usize].region_type != RegionType::Noise {
                    ps.add_box(&h.bb, clean_part, pblob);
                }
            }
            ps.compute_limits(&h.bb, clean_part);
            let fragmented = ps.copy_but_dont_own_blobs(clean_part);
            // InsertTextPartition
            if self.allow_text_partition(ps, clean_part) {
                self.clean_part_grid.insert(ps, true, true, clean_part);
            } else {
                ps.delete_part(clean_part);
            }
            self.split_and_insert_fragmented_text_partition(h, ps, fragmented);
            if leader_part != NIL {
                ps.compute_limits(&h.bb, leader_part);
                // InsertLeaderPartition
                if !ps.is_empty(leader_part) && ps[leader_part].bounding_box.area() > 0 {
                    self.leader_and_ruling_grid
                        .insert(ps, true, true, leader_part);
                } else {
                    ps.delete_part(leader_part);
                }
            }
        }
        self.clean_part_grid.find_partition_partners_all(ps);
        self.clean_part_grid
            .refine_partition_partners(ps, &mut h.bb, false);
    }

    /// `LocateTables(grid, all_columns, width_cb)`
    pub fn locate_tables(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        sets: &mut Sets,
        grid: &mut PartGrid,
        columns: &[u32],
        width_cb: &dyn Fn(i32) -> bool,
    ) {
        // InitializePartitions
        self.find_neighbors(ps);
        self.set_partition_spacings(ps, sets, columns);
        let mut cg = std::mem::take(&mut self.clean_part_grid);
        self.set_global_spacings(h, ps, &mut cg, true);
        self.clean_part_grid = cg;
        self.mark_table_partitions(h, ps);
        let column_blocks = self.seg_links.new_list();
        self.get_column_blocks(ps, sets, columns, column_blocks);
        self.set_columns_type(ps, column_blocks);
        let segs = self.seg_links.ids(column_blocks);
        self.seg_links.clear(column_blocks);
        for s in segs {
            let sv = &self.segs;
            self.col_seg_grid
                .insert_bbox(true, true, s, &|i| sv[i as usize].bx);
        }
        self.grid_merge_column_blocks();
        let table_columns = self.get_table_columns(ps);
        let table_regions = self.get_table_regions(&table_columns);
        for s in table_regions {
            let sv = &self.segs;
            self.table_grid
                .insert_bbox(true, true, s, &|i| sv[i as usize].bx);
        }
        self.grid_merge_table_regions(ps);
        self.adjust_table_boundaries(ps);
        self.grid_merge_table_regions(ps);
        self.delete_single_column_tables(h, ps);
        self.make_table_blocks(h, ps, sets, grid, columns, width_cb);
    }

    /// `SplitAndInsertFragmentedTextPartition(part)`
    fn split_and_insert_fragmented_text_partition(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        part: u32,
    ) {
        if ps.is_empty(part) {
            ps.delete_part(part);
            return;
        }
        assert!(ps[part].median_width > 0);
        let k_threshold = ps[part].median_width as f64 * K_SPLIT_PARTITION_SIZE;
        let mut right_part = part;
        let mut found_split = true;
        while found_split {
            found_split = false;
            let mut previous_right = i32::MIN;
            for b in ps.boxes(right_part) {
                let bx = h.bb[b as usize].bx;
                if previous_right != i32::MIN && (bx.l - previous_right) as f64 > k_threshold {
                    let mid_x = (bx.l + previous_right) / 2;
                    let left_part = right_part;
                    right_part = ps.split_at(&mut h.bb, left_part, mid_x);
                    self.insert_fragmented_text_partition(ps, left_part);
                    found_split = true;
                    break;
                }
                previous_right = previous_right.max(bx.r);
            }
        }
        self.insert_fragmented_text_partition(ps, right_part);
    }

    /// `InsertFragmentedTextPartition`
    fn insert_fragmented_text_partition(&mut self, ps: &mut Parts, part: u32) {
        assert!(part != NIL);
        if self.allow_text_partition(ps, part) {
            self.fragmented_text_grid.insert(ps, true, true, part);
        } else {
            ps.delete_part(part);
        }
    }

    /// `AllowTextPartition`
    fn allow_text_partition(&self, ps: &Parts, part: u32) -> bool {
        let height_required = self.global_median_xheight as f64 * K_ALLOW_TEXT_HEIGHT;
        let width_required = self.global_median_blob_width as f64 * K_ALLOW_TEXT_WIDTH;
        let median_area = self.global_median_xheight * self.global_median_blob_width;
        let area_per_blob_required = median_area as f64 * K_ALLOW_TEXT_AREA;
        let p = &ps[part];
        p.median_height as f64 > height_required
            && p.median_width as f64 > width_required
            && p.bounding_box.area() as f64 > area_per_blob_required * ps.boxes_count(part) as f64
    }

    /// `AllowBlob`
    fn allow_blob(&self, bx: &TBox) -> bool {
        let height_required = self.global_median_xheight as f64 * K_ALLOW_BLOB_HEIGHT;
        let width_required = self.global_median_blob_width as f64 * K_ALLOW_BLOB_WIDTH;
        let median_area = self.global_median_xheight * self.global_median_blob_width;
        let area_required = median_area as f64 * K_ALLOW_BLOB_AREA;
        bx.height() as f64 > height_required
            && bx.width() as f64 > width_required
            && bx.area() as f64 > area_required
    }

    /// `GetColumnBlocks(all_columns, column_blocks)`
    fn get_column_blocks(
        &mut self,
        ps: &Parts,
        sets: &Sets,
        all_columns: &[u32],
        column_blocks: ListId,
    ) {
        for i in 0..self.gridheight() {
            let columns = all_columns[i as usize];
            if columns != NIL {
                let gsz = self.gridsize();
                let boxes = sets.get_column_boxes(ps, columns, i * gsz, (i + 1) * gsz);
                let new_blocks = self.seg_links.new_list();
                for b in boxes {
                    let s = self.new_seg(&b);
                    self.seg_links.push_back(new_blocks, s);
                }
                self.group_column_blocks(new_blocks, column_blocks);
            }
        }
    }

    /// `GroupColumnBlocks(new_blocks, column_blocks)`
    fn group_column_blocks(&mut self, new_blocks: ListId, column_blocks: ListId) {
        let mut src_it = EIt::new(&self.seg_links, new_blocks);
        let mut dest_it = EIt::new(&self.seg_links, column_blocks);
        src_it.mark_cycle_pt();
        while !src_it.cycled_list(&self.seg_links) {
            let src_seg = src_it.data();
            let src_box = self.segs[src_seg as usize].bx;
            let mut match_found = false;
            dest_it.mark_cycle_pt();
            while !dest_it.cycled_list(&self.seg_links) {
                let dest_seg = dest_it.data();
                let dest_box = self.segs[dest_seg as usize].bx;
                if consecutive_boxes(&src_box, &dest_box) {
                    self.segs[dest_seg as usize].insert_box(&src_box);
                    match_found = true;
                    src_it.extract(&mut self.seg_links);
                    self.segs[src_seg as usize].alive = false;
                    break;
                }
                dest_it.forward(&self.seg_links);
            }
            if !match_found {
                let e = src_it.extract(&mut self.seg_links);
                dest_it.add_after_then_move(&mut self.seg_links, e);
            }
            src_it.forward(&self.seg_links);
        }
    }

    /// `SetPartitionSpacings(grid, all_columns)` (on clean_part_grid_)
    fn set_partition_spacings(&mut self, ps: &mut Parts, sets: &Sets, all_columns: &[u32]) {
        let grid = &self.clean_part_grid;
        let mut gs = GridSearch::new();
        gs.start_full_search(&grid.g);
        loop {
            let part = grid.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            let columns = all_columns[gs.grid_y() as usize];
            let bx = ps[part].bounding_box;
            let y = ps[part].mid_y();
            let (left_column, right_column) = if columns != NIL {
                (
                    sets.column_containing(ps, columns, bx.l, y),
                    sets.column_containing(ps, columns, bx.r, y),
                )
            } else {
                (NIL, NIL)
            };
            if left_column != NIL {
                let left_space = 0.max(bx.l - ps[left_column].left_at_y(y));
                ps[part].space_to_left = left_space;
            }
            if right_column != NIL {
                let right_space = 0.max(ps[right_column].right_at_y(y) - bx.r);
                ps[part].space_to_right = right_space;
            }
            let is_img = |t: PolyType| {
                t == PolyType::PulloutImage
                    || t == PolyType::FlowingImage
                    || t == PolyType::HeadingImage
            };
            let mut hs = GridSearch::new();
            hs.start_side_search(&grid.g, bx.l, bx.b, bx.t);
            loop {
                let neighbor = hs.next_side_search(&grid.g, true);
                if neighbor == NIL {
                    break;
                }
                if is_img(ps[neighbor].type_) {
                    let right = ps[neighbor].bounding_box.r;
                    if right < bx.l {
                        let space = (bx.l - right).min(ps[part].space_to_left);
                        ps[part].space_to_left = space;
                    }
                }
            }
            hs.start_side_search(&grid.g, bx.l, bx.b, bx.t);
            loop {
                let neighbor = hs.next_side_search(&grid.g, false);
                if neighbor == NIL {
                    break;
                }
                if is_img(ps[neighbor].type_) {
                    let left = ps[neighbor].bounding_box.l;
                    if left > bx.r {
                        let space = (left - bx.r).min(ps[part].space_to_right);
                        ps[part].space_to_right = space;
                    }
                }
            }
            let upper_part = ps.singleton_partner(part, true);
            ps[part].space_above = if upper_part != NIL {
                0.max(ps[upper_part].bounding_box.b - ps[part].bounding_box.b)
            } else {
                i32::MAX
            };
            let lower_part = ps.singleton_partner(part, false);
            ps[part].space_below = if lower_part != NIL {
                0.max(ps[part].bounding_box.b - ps[lower_part].bounding_box.b)
            } else {
                i32::MAX
            };
        }
    }

    /// `SetGlobalSpacings(grid)`; `clean`: grid = clean_part_grid_ (informational only)
    fn set_global_spacings(&mut self, h: &Heap, ps: &Parts, grid: &mut PartGrid, _clean: bool) {
        let mut xheight_stats = Stats::new(0, K_MAX_VERTICAL_SPACING);
        let mut width_stats = Stats::new(0, K_MAX_BLOB_WIDTH);
        let mut ledding_stats = Stats::new(0, K_MAX_VERTICAL_SPACING);
        let mut gs = GridSearch::new();
        gs.set_unique_mode(true);
        gs.start_full_search(&grid.g);
        loop {
            let part = grid.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if ps[part].is_text_type() {
                for b in ps.boxes(part) {
                    xheight_stats.add(h.bb[b as usize].bx.height(), 1);
                    width_stats.add(h.bb[b as usize].bx.width(), 1);
                }
                ledding_stats.add(ps[part].space_above, 1);
                ledding_stats.add(ps[part].space_below, 1);
            }
        }
        self.global_median_xheight = (xheight_stats.median() + 0.5) as i32;
        self.global_median_blob_width = (width_stats.median() + 0.5) as i32;
        self.global_median_ledding = (ledding_stats.median() + 0.5) as i32;
    }

    /// `FindNeighbors`
    fn find_neighbors(&mut self, ps: &mut Parts) {
        for part in self.clean_part_grid.all_parts(ps) {
            let upper = ps.singleton_partner(part, true);
            if upper != NIL {
                ps[part].nearest_neighbor_above = upper;
            }
            let lower = ps.singleton_partner(part, false);
            if lower != NIL {
                ps[part].nearest_neighbor_below = lower;
            }
        }
    }

    /// `MarkTablePartitions`
    fn mark_table_partitions(&mut self, h: &Heap, ps: &mut Parts) {
        self.mark_partitions_using_local_information(h, ps);
        self.filter_false_alarms(h, ps);
        self.smooth_table_partition_runs(ps);
        self.filter_false_alarms(h, ps);
    }

    /// `MarkPartitionsUsingLocalInformation`
    fn mark_partitions_using_local_information(&mut self, h: &Heap, ps: &mut Parts) {
        for part in self.clean_part_grid.all_parts(ps) {
            if !ps[part].is_text_type() {
                continue;
            }
            if ps[part].median_height as f64
                > K_MAX_TABLE_CELL_XHEIGHT * self.global_median_xheight as f64
            {
                continue;
            }
            if self.has_wide_or_no_inter_word_gap(h, ps, part) || self.has_leader_adjacent(ps, part)
            {
                ps[part].set_table_type();
            }
        }
    }

    /// `HasWideOrNoInterWordGap`
    fn has_wide_or_no_inter_word_gap(&self, h: &Heap, ps: &Parts, part: u32) -> bool {
        assert!(ps[part].is_text_type());
        let p = &ps[part];
        let n = ps.boxes_count(part);
        if p.bounding_box.width() < K_MIN_BOXES_IN_TEXT_PARTITION * p.median_height
            && n < K_MIN_BOXES_IN_TEXT_PARTITION
        {
            return true;
        }
        let mut previous_x1 = -1;
        let mut largest_partition_gap_found = -1;
        let max_gap = K_MAX_GAP_IN_TEXT_PARTITION * p.median_height as f64;
        let min_gap = K_MIN_MAX_GAP_IN_TEXT_PARTITION * p.median_height as f64;
        for b in ps.boxes(part) {
            let bx = h.bb[b as usize].bx;
            let current_x0 = bx.l;
            let current_x1 = bx.r;
            if previous_x1 != -1 {
                let gap = current_x0 - previous_x1;
                if gap < 0 && ((-gap) as f64) < p.median_height as f64 * K_MAX_BLOB_OVERLAP_FACTOR {
                    previous_x1 = previous_x1.max(current_x1);
                    continue;
                }
                if gap as f64 > max_gap {
                    return true;
                }
                if gap > largest_partition_gap_found {
                    largest_partition_gap_found = gap;
                }
            }
            previous_x1 = current_x1;
        }
        if p.bounding_box.width() > K_MAX_BOXES_IN_DATA_PARTITION * p.median_height
            || n > K_MAX_BOXES_IN_DATA_PARTITION
        {
            return false;
        }
        if largest_partition_gap_found == -1 {
            return true;
        }
        (largest_partition_gap_found as f64) < min_gap
    }

    /// `HasLeaderAdjacent`
    fn has_leader_adjacent(&self, ps: &Parts, part: u32) -> bool {
        if ps[part].flow == FlowType::Leader {
            return true;
        }
        let bx = ps[part].bounding_box;
        let search_size = K_ADJACENT_LEADER_SEARCH_PADDING * self.global_median_xheight;
        let top = bx.t + search_size;
        let bottom = bx.b - search_size;
        let g = &self.leader_and_ruling_grid.g;
        let mut hs = GridSearch::new();
        for direction in 0..2 {
            let right_to_left = direction == 0;
            let x = if right_to_left { bx.r } else { bx.l };
            hs.start_side_search(g, x, bottom, top);
            loop {
                let leader = hs.next_side_search(g, right_to_left);
                if leader == NIL {
                    break;
                }
                if ps[leader].flow != FlowType::Leader {
                    continue;
                }
                assert!(part != leader);
                if !ps[part].is_in_same_column_as(&ps[leader]) {
                    break;
                }
                if !ps[leader].v_significant_core_overlap(&ps[part]) {
                    continue;
                }
                return true;
            }
        }
        false
    }

    /// `FilterFalseAlarms`
    fn filter_false_alarms(&mut self, h: &Heap, ps: &mut Parts) {
        self.filter_paragraph_endings(h, ps);
        self.filter_header_and_footer(ps);
    }

    /// `FilterParagraphEndings`
    fn filter_paragraph_endings(&mut self, h: &Heap, ps: &mut Parts) {
        for part in self.clean_part_grid.all_parts(ps) {
            if ps[part].type_ != PolyType::Table {
                continue;
            }
            let upper_part = ps[part].nearest_neighbor_above;
            if upper_part == NIL {
                continue;
            }
            if ps[upper_part].type_ != PolyType::FlowingText {
                continue;
            }
            let (pb, ub) = (ps[part].bounding_box, ps[upper_part].bounding_box);
            if ub.width() < 2 * pb.width() {
                continue;
            }
            let mid = (pb.l + pb.r) / 2;
            let upper_mid = (ub.l + ub.r) / 2;
            let (current_spacing, upper_spacing);
            if self.left_to_right_language {
                let left = pb.l.min(ub.l);
                current_spacing = mid - left;
                upper_spacing = upper_mid - left;
            } else {
                let right = pb.r.max(ub.r);
                current_spacing = right - mid;
                upper_spacing = right - upper_mid;
            }
            if current_spacing as f64 * K_PARAGRAPH_ENDING_PREVIOUS_LINE_RATIO
                > upper_spacing as f64
            {
                continue;
            }
            if !ps[part].matching_sizes(&ps[upper_part])
                || !ps.matching_stroke_width(
                    &h.bb,
                    part,
                    upper_part,
                    K_STROKE_WIDTH_FRACTIONAL_TOLERANCE,
                    K_STROKE_WIDTH_CONSTANT_TOLERANCE,
                )
            {
                continue;
            }
            if ps[part].space_to_left as f64
                > K_MAX_PARAGRAPH_ENDING_LEFT_SPACE_MULTIPLE * ps[part].median_height as f64
            {
                continue;
            }
            if (ub.width() as f64)
                < K_MIN_PARAGRAPH_ENDING_TEXT_TO_WHITESPACE_RATIO
                    * ps[upper_part].space_to_right as f64
            {
                continue;
            }
            let (sa, sb) = (ps[part].space_above, ps[part].space_below);
            if sa >= sb || sa > 2 * self.global_median_ledding {
                continue;
            }
            ps[part].clear_table_type();
        }
    }

    /// `FilterHeaderAndFooter`
    fn filter_header_and_footer(&mut self, ps: &mut Parts) {
        let mut header = NIL;
        let mut footer = NIL;
        let mut max_top = i32::MIN;
        let mut min_bottom = i32::MAX;
        for part in self.clean_part_grid.all_parts(ps) {
            if !ps[part].is_text_type() {
                continue;
            }
            let top = ps[part].bounding_box.t;
            let bottom = ps[part].bounding_box.b;
            if top > max_top {
                max_top = top;
                header = part;
            }
            if bottom < min_bottom {
                min_bottom = bottom;
                footer = part;
            }
        }
        if header != NIL {
            ps[header].clear_table_type();
        }
        if footer != NIL {
            ps[footer].clear_table_type();
        }
    }

    /// `SmoothTablePartitionRuns`
    fn smooth_table_partition_runs(&mut self, ps: &mut Parts) {
        for part in self.clean_part_grid.all_parts(ps) {
            let t = ps[part].type_;
            if t >= PolyType::Table || t == PolyType::Unknown {
                continue;
            }
            let upper_part = ps[part].nearest_neighbor_above;
            let lower_part = ps[part].nearest_neighbor_below;
            if upper_part == NIL || lower_part == NIL {
                continue;
            }
            if ps[upper_part].type_ == PolyType::Table && ps[lower_part].type_ == PolyType::Table {
                ps[part].set_table_type();
            }
        }
        for part in self.clean_part_grid.all_parts(ps) {
            if ps[part].type_ != PolyType::Table {
                continue;
            }
            let upper_part = ps[part].nearest_neighbor_above;
            let lower_part = ps[part].nearest_neighbor_below;
            if (upper_part != NIL && ps[upper_part].type_ != PolyType::Table)
                && (lower_part != NIL && ps[lower_part].type_ != PolyType::Table)
            {
                ps[part].clear_table_type();
            }
        }
    }

    /// `SetColumnsType(column_blocks)`
    fn set_columns_type(&mut self, ps: &Parts, column_blocks: ListId) {
        let mut it = EIt::new(&self.seg_links, column_blocks);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.seg_links) {
            let seg = it.data();
            let bx = self.segs[seg as usize].bx;
            let mut num_table_cells = 0;
            let mut num_text_cells = 0;
            let mut rs = GridSearch::new();
            rs.set_unique_mode(true);
            rs.start_rect_search(&self.clean_part_grid.g, &bx);
            loop {
                let part = self.clean_part_grid.next_rect(&mut rs, ps);
                if part == NIL {
                    break;
                }
                if ps[part].type_ == PolyType::Table {
                    num_table_cells += 1;
                } else if ps[part].type_ == PolyType::FlowingText {
                    num_text_cells += 1;
                }
            }
            if num_table_cells == 0 && num_text_cells == 0 {
                it.extract(&mut self.seg_links);
                self.segs[seg as usize].alive = false;
            } else {
                let s = &mut self.segs[seg as usize];
                s.num_table_cells = num_table_cells;
                s.num_text_cells = num_text_cells;
                s.set_type();
            }
            it.forward(&self.seg_links);
        }
    }

    /// `GridMergeColumnBlocks`
    fn grid_merge_column_blocks(&mut self) {
        let margin = self.gridsize();
        let (bleft, tright) = (self.bleft(), self.tright());
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.col_seg_grid);
        loop {
            let seg = {
                let sv = &self.segs;
                gs.next_full_search(&self.col_seg_grid, &|i| sv[i as usize].bx)
            };
            if seg == NIL {
                break;
            }
            if self.segs[seg as usize].type_ != ColSegType::Text {
                continue;
            }
            let mut modified = false;
            loop {
                let mut bx = self.segs[seg as usize].bx;
                let top_range = (bx.t + margin).min(tright.y);
                let bottom_range = (bx.b - margin).max(bleft.y);
                bx.set_top(top_range);
                bx.set_bottom(bottom_range);
                let mut neighbor_found = false;
                let mut rs = GridSearch::new();
                rs.start_rect_search(&self.col_seg_grid, &bx);
                loop {
                    let neighbor = {
                        let sv = &self.segs;
                        rs.next_rect_search(&self.col_seg_grid, &|i| sv[i as usize].bx)
                    };
                    if neighbor == NIL {
                        break;
                    }
                    if neighbor == seg {
                        continue;
                    }
                    let neighbor_box = self.segs[neighbor as usize].bx;
                    if neighbor_box.overlap_fraction(&bx) >= 0.9 {
                        self.segs[seg as usize].insert_box(&neighbor_box);
                        modified = true;
                        {
                            let sv = &self.segs;
                            rs.remove_bbox(&mut self.col_seg_grid, &|i| sv[i as usize].bx);
                        }
                        gs.reposition_iterator(&self.col_seg_grid);
                        self.segs[neighbor as usize].alive = false;
                        continue;
                    }
                    if self.segs[neighbor as usize].type_ != ColSegType::Table {
                        continue;
                    }
                    if neighbor_box.major_x_overlap(&bx) && !bx.contains(&neighbor_box) {
                        self.segs[seg as usize].insert_box(&neighbor_box);
                        neighbor_found = true;
                        modified = true;
                        {
                            let sv = &self.segs;
                            rs.remove_bbox(&mut self.col_seg_grid, &|i| sv[i as usize].bx);
                        }
                        gs.reposition_iterator(&self.col_seg_grid);
                        self.segs[neighbor as usize].alive = false;
                    }
                }
                if !neighbor_found {
                    break;
                }
            }
            if modified {
                {
                    let sv = &self.segs;
                    gs.remove_bbox(&mut self.col_seg_grid, &|i| sv[i as usize].bx);
                }
                let sv = &self.segs;
                self.col_seg_grid
                    .insert_bbox(true, true, seg, &|i| sv[i as usize].bx);
                gs.reposition_iterator(&self.col_seg_grid);
            }
        }
    }

    /// `GetTableColumns(table_columns)`
    fn get_table_columns(&mut self, ps: &mut Parts) -> Vec<u32> {
        let mut out = Vec::new();
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.clean_part_grid.g);
        loop {
            let part = self.clean_part_grid.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if ps[part].inside_table_column || ps[part].type_ != PolyType::Table {
                continue;
            }
            let bx = ps[part].bounding_box;
            let col = self.new_seg(&bx);
            ps[part].inside_table_column = true;
            let mut vs = GridSearch::new();
            vs.start_vertical_search(&self.clean_part_grid.g, bx.l, bx.r, bx.b);
            let mut found_neighbours = false;
            loop {
                let neighbor = vs.next_vertical_search(&self.clean_part_grid.g, true);
                if neighbor == NIL {
                    break;
                }
                if ps[neighbor].inside_table_column {
                    continue;
                }
                if ps[neighbor].is_horizontal_line() {
                    continue;
                }
                if ps[neighbor].type_ != PolyType::Table {
                    break;
                }
                let nb = ps[neighbor].bounding_box;
                self.segs[col as usize].insert_box(&nb);
                ps[neighbor].inside_table_column = true;
                found_neighbours = true;
            }
            if found_neighbours {
                out.push(col);
            } else {
                ps[part].inside_table_column = false;
                self.segs[col as usize].alive = false;
            }
        }
        out
    }

    /// `GetTableRegions(table_columns, table_regions)`
    fn get_table_regions(&mut self, table_columns: &[u32]) -> Vec<u32> {
        let mut out = Vec::new();
        let bleft_y = self.bleft().y;
        let page_height = self.tright().y - bleft_y;
        assert!(page_height > 0);
        let mut table_region = vec![false; page_height as usize];
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.col_seg_grid);
        loop {
            let part = {
                let sv = &self.segs;
                gs.next_full_search(&self.col_seg_grid, &|i| sv[i as usize].bx)
            };
            if part == NIL {
                break;
            }
            let part_box = self.segs[part as usize].bx;
            table_region.iter_mut().for_each(|v| *v = false);
            for &c in table_columns {
                let col_box = self.segs[c as usize].bx;
                let ib = col_box.intersection(&part_box);
                for i in ib.b..ib.t {
                    if let Some(v) = table_region.get_mut((i - bleft_y) as usize) {
                        *v = true;
                    }
                }
            }
            let mut current_table_box = TBox::NULL;
            current_table_box.set_left(part_box.l);
            current_table_box.set_right(part_box.r);
            for i in 1..page_height {
                let (prev, cur) = (table_region[(i - 1) as usize], table_region[i as usize]);
                if !prev && cur {
                    current_table_box.set_bottom(i + bleft_y);
                }
                if prev && !cur {
                    current_table_box.set_top(i + bleft_y);
                    if !current_table_box.null_box() {
                        let seg = self.new_seg(&current_table_box);
                        out.push(seg);
                    }
                }
            }
        }
        out
    }

    /// `GridMergeTableRegions`
    fn grid_merge_table_regions(&mut self, ps: &Parts) {
        let (bleft, tright) = (self.bleft(), self.tright());
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.table_grid);
        loop {
            let seg = {
                let sv = &self.segs;
                gs.next_full_search(&self.table_grid, &|i| sv[i as usize].bx)
            };
            if seg == NIL {
                break;
            }
            let mut modified = false;
            loop {
                // `const TBOX &box = seg->bounding_box()`: live reference
                let mut search_region = self.segs[seg as usize].bx;
                search_region.set_left(bleft.x);
                search_region.set_right(tright.x);
                let mut neighbor_found = false;
                let mut rs = GridSearch::new();
                rs.start_rect_search(&self.table_grid, &search_region);
                loop {
                    let neighbor = {
                        let sv = &self.segs;
                        rs.next_rect_search(&self.table_grid, &|i| sv[i as usize].bx)
                    };
                    if neighbor == NIL {
                        break;
                    }
                    if neighbor == seg {
                        continue;
                    }
                    let neighbor_box = self.segs[neighbor as usize].bx;
                    let bx = self.segs[seg as usize].bx;
                    if neighbor_box.overlap_fraction(&bx) >= 0.9 {
                        self.segs[seg as usize].insert_box(&neighbor_box);
                        {
                            let sv = &self.segs;
                            rs.remove_bbox(&mut self.table_grid, &|i| sv[i as usize].bx);
                        }
                        gs.reposition_iterator(&self.table_grid);
                        self.segs[neighbor as usize].alive = false;
                        modified = true;
                        continue;
                    }
                    if self.belong_to_one_table(ps, &bx, &neighbor_box) {
                        self.segs[seg as usize].insert_box(&neighbor_box);
                        neighbor_found = true;
                        modified = true;
                        {
                            let sv = &self.segs;
                            rs.remove_bbox(&mut self.table_grid, &|i| sv[i as usize].bx);
                        }
                        gs.reposition_iterator(&self.table_grid);
                        self.segs[neighbor as usize].alive = false;
                    }
                }
                if !neighbor_found {
                    break;
                }
            }
            if modified {
                {
                    let sv = &self.segs;
                    gs.remove_bbox(&mut self.table_grid, &|i| sv[i as usize].bx);
                }
                let sv = &self.segs;
                self.table_grid
                    .insert_bbox(true, true, seg, &|i| sv[i as usize].bx);
                gs.reposition_iterator(&self.table_grid);
            }
        }
    }

    /// `BelongToOneTable(box1, box2)`
    fn belong_to_one_table(&self, ps: &Parts, box1: &TBox, box2: &TBox) -> bool {
        if box1.overlap(box2) {
            return true;
        }
        let bbox = box1.bounding_union(box2);
        let mut rs = GridSearch::new();
        rs.start_rect_search(&self.clean_part_grid.g, &bbox);
        loop {
            let part = self.clean_part_grid.next_rect(&mut rs, ps);
            if part == NIL {
                break;
            }
            let pb = ps[part].bounding_box;
            if pb.overlap(box1) && pb.overlap(box2) && !ps[part].is_image_type() {
                return true;
            }
        }
        false
    }

    /// `AdjustTableBoundaries`
    fn adjust_table_boundaries(&mut self, ps: &Parts) {
        let mut adjusted = Vec::new();
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.table_grid);
        loop {
            let table = {
                let sv = &self.segs;
                gs.next_full_search(&self.table_grid, &|i| sv[i as usize].bx)
            };
            if table == NIL {
                break;
            }
            let table_box = self.segs[table as usize].bx;
            let mut grown_box = table_box;
            self.grow_table_box(ps, &table_box, &mut grown_box);
            if !grown_box.null_box() {
                let col = self.new_seg(&grown_box);
                adjusted.push(col);
            }
            {
                let sv = &self.segs;
                gs.remove_bbox(&mut self.table_grid, &|i| sv[i as usize].bx);
            }
            self.segs[table as usize].alive = false;
        }
        self.table_grid.clear();
        for seg in adjusted {
            let sv = &self.segs;
            self.table_grid
                .insert_bbox(true, true, seg, &|i| sv[i as usize].bx);
        }
    }

    /// `GrowTableBox`
    fn grow_table_box(&self, ps: &Parts, table_box: &TBox, result_box: &mut TBox) {
        let search_box = *table_box;
        self.grow_table_to_include_partials(ps, table_box, &search_box, result_box);
        self.grow_table_to_include_lines(ps, table_box, &search_box, result_box);
        self.include_left_out_column_headers(ps, result_box);
    }

    /// `GrowTableToIncludePartials`
    fn grow_table_to_include_partials(
        &self,
        ps: &Parts,
        table_box: &TBox,
        search_range: &TBox,
        result_box: &mut TBox,
    ) {
        for grid in [&self.fragmented_text_grid, &self.leader_and_ruling_grid] {
            let mut rs = GridSearch::new();
            rs.start_rect_search(&grid.g, search_range);
            loop {
                let part = grid.next_rect(&mut rs, ps);
                if part == NIL {
                    break;
                }
                if ps[part].is_image_type() {
                    continue;
                }
                let pb = ps[part].bounding_box;
                if pb.overlap_fraction(table_box) > K_MIN_OVERLAP_WITH_TABLE {
                    *result_box = result_box.bounding_union(&pb);
                }
            }
        }
    }

    /// `GrowTableToIncludeLines`
    fn grow_table_to_include_lines(
        &self,
        ps: &Parts,
        table_box: &TBox,
        search_range: &TBox,
        result_box: &mut TBox,
    ) {
        let grid = &self.leader_and_ruling_grid;
        let mut rs = GridSearch::new();
        rs.set_unique_mode(true);
        rs.start_rect_search(&grid.g, search_range);
        loop {
            let part = grid.next_rect(&mut rs, ps);
            if part == NIL {
                break;
            }
            if !ps[part].is_line_type() {
                continue;
            }
            let pb = ps[part].bounding_box;
            if result_box.contains(&pb) {
                continue;
            }
            if self.hline_belongs_to_table(ps, part, table_box) {
                *result_box = result_box.bounding_union(&pb);
            }
        }
    }

    /// `HLineBelongsToTable(part, table_box)`
    fn hline_belongs_to_table(&self, ps: &Parts, part: u32, table_box: &TBox) -> bool {
        if !ps[part].is_horizontal_line() {
            return false;
        }
        let pb = ps[part].bounding_box;
        if !pb.major_x_overlap(table_box) {
            return false;
        }
        let bbox = pb.bounding_union(table_box);
        let mut num_extra_partitions = 0;
        let mut extra_space_to_right = 0;
        let mut extra_space_to_left = 0;
        for grid in [&self.clean_part_grid, &self.leader_and_ruling_grid] {
            let mut rs = GridSearch::new();
            rs.set_unique_mode(true);
            rs.start_rect_search(&grid.g, &bbox);
            loop {
                let extra_part = grid.next_rect(&mut rs, ps);
                if extra_part == NIL {
                    break;
                }
                let eb = ps[extra_part].bounding_box;
                if eb.overlap_fraction(table_box) > K_MIN_OVERLAP_WITH_TABLE {
                    continue;
                }
                if ps[extra_part].is_image_type() {
                    continue;
                }
                num_extra_partitions += 1;
                if ps[extra_part].type_ == PolyType::Table || ps[extra_part].is_line_type() {
                    extra_space_to_right += 1;
                    extra_space_to_left += 1;
                    continue;
                }
                let space_threshold = K_SIDE_SPACE_MARGIN * ps[part].median_height;
                if ps[extra_part].space_to_right > space_threshold {
                    extra_space_to_right += 1;
                }
                if ps[extra_part].space_to_left > space_threshold {
                    extra_space_to_left += 1;
                }
            }
        }
        extra_space_to_right > num_extra_partitions / 2
            || extra_space_to_left > num_extra_partitions / 2
    }

    /// `IncludeLeftOutColumnHeaders(table_box)`
    fn include_left_out_column_headers(&self, ps: &Parts, table_box: &mut TBox) {
        let g = &self.clean_part_grid.g;
        let mut vs = GridSearch::new();
        vs.start_vertical_search(g, table_box.l, table_box.r, table_box.t);
        let mut previous_neighbor = NIL;
        loop {
            let neighbor = vs.next_vertical_search(g, false);
            if neighbor == NIL {
                break;
            }
            let max_distance = K_MAX_COLUMN_HEADER_DISTANCE * ps[neighbor].median_height;
            let table_top = table_box.t;
            let bx = ps[neighbor].bounding_box;
            if bx.b - table_top > max_distance {
                break;
            }
            if ps[neighbor].type_ == PolyType::Table || ps[neighbor].is_line_type() {
                table_box.set_top(bx.t);
                previous_neighbor = NIL;
                continue;
            }
            if previous_neighbor == NIL {
                previous_neighbor = neighbor;
            } else {
                let pbx = ps[previous_neighbor].bounding_box;
                if !bx.major_y_overlap(&pbx) {
                    break;
                }
            }
        }
    }

    /// `DeleteSingleColumnTables`
    fn delete_single_column_tables(&mut self, h: &Heap, ps: &Parts) {
        let bleft_x = self.bleft().x;
        let page_width = self.tright().x - bleft_x;
        assert!(page_width > 0);
        let mut proj = vec![0i32; page_width as usize];
        let mut ts = GridSearch::new();
        ts.start_full_search(&self.table_grid);
        loop {
            let table = {
                let sv = &self.segs;
                ts.next_full_search(&self.table_grid, &|i| sv[i as usize].bx)
            };
            if table == NIL {
                break;
            }
            let table_box = self.segs[table as usize].bx;
            proj.iter_mut().for_each(|v| *v = 0);
            let mut rs = GridSearch::new();
            rs.set_unique_mode(true);
            rs.start_rect_search(&self.clean_part_grid.g, &table_box);
            loop {
                let part = self.clean_part_grid.next_rect(&mut rs, ps);
                if part == NIL {
                    break;
                }
                if !ps[part].is_text_type() {
                    continue;
                }
                if ps[part].flow == FlowType::Leader {
                    continue;
                }
                let pb = ps[part].bounding_box;
                if pb.overlap_fraction(&table_box) < K_MIN_OVERLAP_WITH_TABLE {
                    continue;
                }
                // Vertical text is in bottom-edge order. Sweep a local copy
                // from left to right without changing recognition order.
                let mut boxes = ps.boxes(part);
                boxes.sort_unstable_by_key(|&b| h.bb[b as usize].bx.l);
                let mut next_position_to_write = bleft_x;
                for b in boxes {
                    let bx = h.bb[b as usize].bx;
                    let xstart = bx.l.max(next_position_to_write);
                    let xend = bx.r;
                    for i in xstart..xend {
                        if let Some(v) = proj.get_mut((i - bleft_x) as usize) {
                            *v += 1;
                        }
                    }
                    next_position_to_write = next_position_to_write.max(xend);
                }
            }
            if !self.gap_in_x_projection(&mut proj) {
                {
                    let sv = &self.segs;
                    ts.remove_bbox(&mut self.table_grid, &|i| sv[i as usize].bx);
                }
                self.segs[table as usize].alive = false;
            }
        }
    }

    /// `GapInXProjection(xprojection, length)`
    fn gap_in_x_projection(&self, xprojection: &mut [i32]) -> bool {
        let length = xprojection.len();
        let peak_value = xprojection.iter().copied().fold(0, i32::max);
        if peak_value < K_MIN_ROWS_IN_TABLE {
            return false;
        }
        let mut projection_threshold = K_SMALL_TABLE_PROJECTION_THRESHOLD * peak_value as f64;
        if peak_value >= K_LARGE_TABLE_ROW_COUNT {
            projection_threshold = K_LARGE_TABLE_PROJECTION_THRESHOLD * peak_value as f64;
        }
        for v in xprojection.iter_mut() {
            *v = if *v as f64 >= projection_threshold {
                1
            } else {
                0
            };
        }
        let mut largest_gap = 0;
        let mut run_start: i64 = -1;
        for i in 1..length {
            if xprojection[i - 1] != 0 && xprojection[i] == 0 {
                run_start = i as i64;
            }
            if run_start != -1 && xprojection[i - 1] == 0 && xprojection[i] != 0 {
                let gap = i as i64 - run_start;
                if gap > largest_gap {
                    largest_gap = gap;
                }
                run_start = -1;
            }
        }
        largest_gap as f64 > K_MAX_X_PROJECTION_GAP_FACTOR * self.global_median_xheight as f64
    }

    /// `MakeTableBlocks(grid, all_columns, width_cb)`
    fn make_table_blocks(
        &mut self,
        h: &mut Heap,
        ps: &mut Parts,
        sets: &Sets,
        grid: &mut PartGrid,
        all_columns: &[u32],
        width_cb: &dyn Fn(i32) -> bool,
    ) {
        for part in grid.all_parts(ps) {
            if ps[part].type_ == PolyType::Table {
                ps[part].clear_table_type();
            }
        }
        let mut ts = GridSearch::new();
        ts.start_full_search(&self.table_grid);
        loop {
            let table = {
                let sv = &self.segs;
                ts.next_full_search(&self.table_grid, &|i| sv[i as usize].bx)
            };
            if table == NIL {
                break;
            }
            let table_box = self.segs[table as usize].bx;
            let mut rs = GridSearch::new();
            rs.start_rect_search(&grid.g, &table_box);
            let mut table_partition = NIL;
            loop {
                let part = grid.next_rect(&mut rs, ps);
                if part == NIL {
                    break;
                }
                if !ps[part].is_text_type() {
                    continue;
                }
                let pb = ps[part].bounding_box;
                if pb.overlap_fraction(&table_box) > K_MIN_OVERLAP_WITH_TABLE {
                    grid.gs_remove(&mut rs, ps);
                    if table_partition != NIL {
                        ps.absorb(&mut h.bb, table_partition, part, Some(width_cb));
                    } else {
                        table_partition = part;
                    }
                }
            }
            if table_partition != NIL {
                let tb = ps[table_partition].bounding_box;
                let (_, grid_y) = grid.g.grid_coords(tb.l, tb.b);
                let res = self.resolution;
                ps.set_partition_type(sets, res, table_partition, all_columns[grid_y as usize]);
                ps[table_partition].set_table_type();
                ps[table_partition].blob_type = RegionType::Text;
                ps[table_partition].flow = FlowType::Chain;
                ps.set_blob_types(&mut h.bb, table_partition);
                grid.insert(ps, true, true, table_partition);
            }
        }
    }

    /// Table boxes found (table_grid_ during a full search; for verification)
    pub fn table_boxes(&self) -> Vec<TBox> {
        let mut out = Vec::new();
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.table_grid);
        loop {
            let sv = &self.segs;
            let s = gs.next_full_search(&self.table_grid, &|i| sv[i as usize].bx);
            if s == NIL {
                break;
            }
            out.push(self.segs[s as usize].bx);
        }
        out
    }
}

/// `ConsecutiveBoxes(b1, b2)`
fn consecutive_boxes(b1: &TBox, b2: &TBox) -> bool {
    let x_margin = 20;
    let y_margin = 5;
    (b1.l - b2.l).abs() < x_margin
        && (b1.r - b2.r).abs() < x_margin
        && ((b1.t - b2.b).abs() < y_margin || (b2.t - b1.b).abs() < y_margin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reflect_x(bx: TBox, reflected_rtl: bool) -> TBox {
        if reflected_rtl {
            TBox {
                l: -bx.r,
                b: bx.b,
                r: -bx.l,
                t: bx.t,
            }
        } else {
            bx
        }
    }

    fn build_table_fixture(
        reflected_rtl: bool,
        rows: i32,
        row_partitions: &[&[(i32, i32)]],
    ) -> (TableFinder, Heap, Parts) {
        let (bleft, tright) = if reflected_rtl {
            (ICoord::new(-400, 0), ICoord::new(0, 300))
        } else {
            (ICoord::new(0, 0), ICoord::new(400, 300))
        };
        let mut tf = TableFinder::new();
        tf.init(10, bleft, tright);
        tf.global_median_xheight = 12;
        let mut h = Heap::default();
        let mut ps = Parts::new();

        for row in 0..rows {
            let y0 = 30 + row * 24;
            let y1 = y0 + 12;
            for blobs in row_partitions {
                let part = ps.new_part(RegionType::Text, ICoord::new(0, 1));
                ps[part].type_ = PolyType::FlowingText;
                for &(l, r) in *blobs {
                    let b = h.new_bbox(NIL);
                    h.bb[b as usize].bx = reflect_x(TBox { l, b: y0, r, t: y1 }, reflected_rtl);
                    ps.add_box(&h.bb, part, b);
                }
                tf.clean_part_grid.insert(&ps, true, true, part);
            }
        }

        let table_box = reflect_x(
            TBox {
                l: 35,
                b: 20,
                r: 225,
                t: 230,
            },
            reflected_rtl,
        );
        let seg = tf.new_seg(&table_box);
        let sv = &tf.segs;
        tf.table_grid
            .insert_bbox(true, true, seg, &|i| sv[i as usize].bx);
        (tf, h, ps)
    }

    #[test]
    fn mixed_table_projects_vertical_blobs_in_both_reading_directions() {
        for rtl in [false, true] {
            // A horizontal header and eight vertical partitions. The bottom
            // glyph is on the right, so reading order runs against x order.
            let (mut tf, mut h, mut ps) = build_table_fixture(rtl, 1, &[&[(50, 62), (203, 215)]]);
            for row in 1..=8 {
                let part = ps.new_part(RegionType::VertText, ICoord::new(0, 1));
                ps[part].type_ = PolyType::VerticalText;
                for (i, x) in (if rtl { [50, 203] } else { [203, 50] })
                    .into_iter()
                    .enumerate()
                {
                    let b = h.new_bbox(NIL);
                    let y = 30 + row * 22 + i as i32 * 10;
                    h.bb[b as usize].bx = reflect_x(
                        TBox {
                            l: x,
                            b: y,
                            r: x + 12,
                            t: y + 9,
                        },
                        rtl,
                    );
                    ps.add_box(&h.bb, part, b);
                }
                tf.clean_part_grid.insert(&ps, true, true, part);
            }
            tf.delete_single_column_tables(&h, &ps);
            assert_eq!(tf.table_boxes().len(), 1, "rtl={rtl}");
        }
    }

    #[test]
    fn delete_single_column_tables_keeps_rtl_two_column_tables_and_drops_single_column() {
        // Two single-glyph columns at [50, 62] and [203, 215] across 8 rows (gap = 141 > 2 * 12).
        // Before R17.2 fix, RTL coordinates in [-400, 0] had `next_position_to_write = 0`,
        // zeroing the first blob of every partition and deleting the table.
        let two_cols: &[&[(i32, i32)]] = &[&[(50, 62)], &[(203, 215)]];
        for reflected_rtl in [false, true] {
            let (mut tf, h, ps) = build_table_fixture(reflected_rtl, 8, two_cols);
            tf.delete_single_column_tables(&h, &ps);
            assert_eq!(
                tf.table_boxes().len(),
                1,
                "two-column table should survive (reflected_rtl={reflected_rtl})"
            );
        }

        // Single continuous column at [50, 215] has no interior x-gap and must be deleted in both.
        let one_col: &[&[(i32, i32)]] = &[&[(50, 215)]];
        for reflected_rtl in [false, true] {
            let (mut tf, h, ps) = build_table_fixture(reflected_rtl, 8, one_col);
            tf.delete_single_column_tables(&h, &ps);
            assert!(
                tf.table_boxes().is_empty(),
                "single-column candidate should be deleted (reflected_rtl={reflected_rtl})"
            );
        }
    }

    #[test]
    fn delete_single_column_tables_does_not_double_count_enclosed_blobs_in_rtl() {
        // Two rows (< K_MIN_ROWS_IN_TABLE = 3) with a wide base glyph, a narrower enclosed
        // diacritic, and overlapping neighbours on both sides. Without monotonic
        // `next_position_to_write = next_position_to_write.max(xend)`, the enclosed blob
        // moves the cursor backwards so the following overlapping blob double-counts to
        // peak = 4 >= 3 and falsely keeps the 2-row non-table in both LTR and RTL.
        let cols_with_diacritic: &[&[(i32, i32)]] = &[
            &[(40, 64), (50, 80), (58, 66), (68, 90)],
            &[(170, 194), (180, 210), (188, 196), (198, 220)],
        ];
        for reflected_rtl in [false, true] {
            let (mut tf, h, ps) = build_table_fixture(reflected_rtl, 2, cols_with_diacritic);
            tf.delete_single_column_tables(&h, &ps);
            assert!(
                tf.table_boxes().is_empty(),
                "2-row candidate must not survive via enclosed-blob double-counting (reflected_rtl={reflected_rtl})"
            );
        }
    }
}
