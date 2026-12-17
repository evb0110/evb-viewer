// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/colpartitionset.cpp, src/textord/workingpartset.cpp,
// src/textord/colpartition.cpp
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! colpartitionset.cpp, workingpartset.cpp and the block-producing part of colpartition.cpp
//! (LineSpacingBlocks, MakeBlock, MakeVerticalTextBlock, MoveBlobsToBlock, MakeToRow,
//! AddToWorkingSet, SetPartitionType, ColumnRange) port.
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::blobbox::{Heap, RegionType};
use super::colpart::{ColPartition, K_MAX_SAME_BLOCK_LINE_SPACING, Parts, Span, is_text_type};
use super::elist::{EIt, Links, ListId, NIL};
use super::geom::{ICoord, Stats, TBox};
use super::ocr::{PolyBlock, PolyType};

const K_MIN_COLUMN_WIDTH: f64 = 2.0 / 3.0;

/// ColPartitionSet
#[derive(Clone, Debug)]
pub struct ColPartitionSet {
    pub alive: bool,
    /// ColPartition_LIST (Parts::l)
    pub parts: ListId,
    pub good_column_count: i32,
    pub good_coverage: i32,
    pub bad_coverage: i32,
    pub bounding_box: TBox,
}

/// ColPartitionSet arena
#[derive(Clone, Debug, Default)]
pub struct Sets {
    pub v: Vec<ColPartitionSet>,
}

impl std::ops::Index<u32> for Sets {
    type Output = ColPartitionSet;
    fn index(&self, i: u32) -> &ColPartitionSet {
        &self.v[i as usize]
    }
}

/// Width callback (`WidthCallback`)
pub type WidthCb<'a> = &'a dyn Fn(i32) -> bool;

impl Sets {
    /// `ColPartitionSet(ColPartition_LIST*)`: the list contents are moved
    pub fn new_from_list(&mut self, ps: &mut Parts, list: ListId) -> u32 {
        let parts = ps.new_list();
        let mut it = ps.it(parts);
        it.add_list_after(&mut ps.l, list);
        self.v.push(ColPartitionSet {
            alive: true,
            parts,
            good_column_count: 0,
            good_coverage: 0,
            bad_coverage: 0,
            bounding_box: TBox::NULL,
        });
        let id = (self.v.len() - 1) as u32;
        self.compute_coverage(ps, id);
        id
    }
    /// `ColPartitionSet(ColPartition*)`
    pub fn new_from_part(&mut self, ps: &mut Parts, part: u32) -> u32 {
        let parts = ps.new_list();
        ps.l.push_back(parts, part);
        self.v.push(ColPartitionSet {
            alive: true,
            parts,
            good_column_count: 0,
            good_coverage: 0,
            bad_coverage: 0,
            bounding_box: TBox::NULL,
        });
        let id = (self.v.len() - 1) as u32;
        self.compute_coverage(ps, id);
        id
    }
    /// `delete set`: the partitions inside are deleted too (ELIST destructor)
    pub fn delete_set(&mut self, ps: &mut Parts, s: u32) {
        let l = self.v[s as usize].parts;
        for p in ps.l.ids(l) {
            ps.delete_part(p);
        }
        ps.l.clear(l);
        self.v[s as usize].alive = false;
    }
    pub fn parts(&self, ps: &Parts, s: u32) -> Vec<u32> {
        ps.l.ids(self.v[s as usize].parts)
    }
    pub fn empty(&self, ps: &Parts, s: u32) -> bool {
        ps.l.empty(self.v[s as usize].parts)
    }
    pub fn column_count(&self, ps: &Parts, s: u32) -> i32 {
        ps.l.length(self.v[s as usize].parts)
    }

    /// `GoodColumnCount`
    pub fn good_column_count(&self, ps: &Parts, s: u32) -> i32 {
        self.parts(ps, s)
            .iter()
            .filter(|&&p| ps[p].good_width)
            .count() as i32
    }

    /// `GetColumnByIndex`
    pub fn get_column_by_index(&self, ps: &Parts, s: u32, index: i32) -> u32 {
        let ids = self.parts(ps, s);
        if index >= 0 && (index as usize) < ids.len() {
            ids[index as usize]
        } else {
            NIL
        }
    }

    /// `ColumnContaining`
    pub fn column_containing(&self, ps: &Parts, s: u32, x: i32, y: i32) -> u32 {
        for p in self.parts(ps, s) {
            if ps[p].column_contains(x, y) {
                return p;
            }
        }
        NIL
    }

    /// `RelinquishParts`: removes the partitions from the list without deleting them
    pub fn relinquish_parts(&mut self, ps: &mut Parts, s: u32) {
        let l = self.v[s as usize].parts;
        ps.l.clear(l);
    }

    /// `ImproveColumnCandidate`
    pub fn improve_column_candidate(
        &mut self,
        ps: &mut Parts,
        s: u32,
        cb: WidthCb,
        src_sets: &[u32],
    ) {
        let l = self.v[s as usize].parts;
        for &column_set in src_sets {
            if column_set == NIL {
                continue;
            }
            let mut part_it = ps.it(l);
            assert!(!part_it.empty(&ps.l));
            let mut prev_right = i32::MIN;
            part_it.mark_cycle_pt();
            let cols = self.parts(ps, column_set);
            for col_part in cols {
                if ps[col_part].blob_type < RegionType::Unknown {
                    continue;
                }
                let col_left = ps[col_part].left_key;
                let col_right = ps[col_part].right_key;
                let mut part = part_it.data();
                while !part_it.at_last(&ps.l) && ps[part].right_key < col_left {
                    prev_right = ps[part].right_key;
                    part_it.forward(&ps.l);
                    part = part_it.data();
                }
                let mut part_left = ps[part].left_key;
                let part_right = ps[part].right_key;
                if part_right < col_left || col_right < part_left {
                    let copy = ps.shallow_copy(col_part);
                    self.add_partition(ps, s, copy, &mut part_it);
                    continue;
                }
                let part_width_ok = cb(ps[part].key_width(part_left, part_right));
                if col_left < part_left && col_left > prev_right {
                    let col_box_left = ps[col_part].box_left_key();
                    let tab_width_ok = cb(ps[part].key_width(col_left, part_right));
                    let box_width_ok = cb(ps[part].key_width(col_box_left, part_right));
                    let src = ps[col_part].clone();
                    if tab_width_ok || !part_width_ok {
                        ps[part].copy_left_tab(&src, false);
                        ps.set_column_goodness(part, cb);
                    } else if col_box_left < part_left && box_width_ok {
                        ps[part].copy_left_tab(&src, true);
                        ps.set_column_goodness(part, cb);
                    }
                    part_left = ps[part].left_key;
                }
                if col_right > part_right
                    && (part_it.at_last(&ps.l)
                        || ps[part_it.data_relative(&ps.l, 1)].left_key > col_right)
                {
                    let col_box_right = ps[col_part].box_right_key();
                    let tab_width_ok = cb(ps[part].key_width(part_left, col_right));
                    let box_width_ok = cb(ps[part].key_width(part_left, col_box_right));
                    let src = ps[col_part].clone();
                    if tab_width_ok || !part_width_ok {
                        ps[part].copy_right_tab(&src, false);
                        ps.set_column_goodness(part, cb);
                    } else if col_box_right > part_right && (box_width_ok || !part_width_ok) {
                        ps[part].copy_right_tab(&src, true);
                        ps.set_column_goodness(part, cb);
                    }
                }
            }
        }
        self.compute_coverage(ps, s);
    }

    /// `AddToColumnSetsIfUnique`: `column_sets` is updated; if the set is not added it is deleted.
    pub fn add_to_column_sets_if_unique(
        &mut self,
        ps: &mut Parts,
        s: u32,
        column_sets: &mut Vec<u32>,
        cb: WidthCb,
    ) {
        if !self.legal_column_candidate(ps, s) {
            self.delete_set(ps, s);
            return;
        }
        for i in 0..column_sets.len() {
            let columns = column_sets[i];
            let (me, c) = (&self.v[s as usize], &self.v[columns as usize]);
            let mut better = me.good_coverage > c.good_coverage;
            if me.good_coverage == c.good_coverage {
                better = me.good_column_count > c.good_column_count;
                if me.good_column_count == c.good_column_count {
                    better = me.bad_coverage > c.bad_coverage;
                }
            }
            if better {
                column_sets.insert(i, s);
                return;
            }
            if self.compatible_columns(ps, columns, s, cb) {
                self.delete_set(ps, s);
                return;
            }
        }
        column_sets.push(s);
    }

    /// `CompatibleColumns(debug, other, cb)` (self = `s`)
    pub fn compatible_columns(&self, ps: &Parts, s: u32, other: u32, cb: WidthCb) -> bool {
        let ol = self.v[other as usize].parts;
        if ps.l.empty(ol) {
            return true;
        }
        let mut it = ps.it(ol);
        it.mark_cycle_pt();
        while !it.cycled_list(&ps.l) {
            let part = it.data();
            let pc = &ps[part];
            if pc.blob_type < RegionType::Unknown {
                it.forward(&ps.l);
                continue;
            }
            let y = pc.mid_y();
            let left = pc.bounding_box.l;
            let right = pc.bounding_box.r;
            let left_col = self.column_containing(ps, s, left, y);
            let right_col = self.column_containing(ps, s, right, y);
            if right_col == NIL || left_col == NIL {
                return false;
            }
            if right_col != left_col && cb(right - left) {
                return false;
            }
            let mut it2 = it;
            while !it2.at_last(&ps.l) {
                it2.forward(&ps.l);
                let next_part = it2.data();
                if !is_text_type(ps[next_part].blob_type) {
                    continue;
                }
                let next_left = ps[next_part].bounding_box.l;
                if next_left == right {
                    break;
                }
                let next_left_col = self.column_containing(ps, s, next_left, y);
                if right_col == next_left_col && pc.good_width && ps[next_part].good_width {
                    return false;
                }
                break;
            }
            it.forward(&ps.l);
        }
        true
    }

    /// `UnmatchedWidth(part_set)` (the Tesseract bug is preserved: the partition box is used, not the blob)
    pub fn unmatched_width(&self, ps: &Parts, s: u32, part_set: u32) -> i32 {
        let mut total_width = 0;
        for part in self.parts(ps, part_set) {
            if !is_text_type(ps[part].blob_type) {
                continue;
            }
            let y = ps[part].mid_y();
            for _b in ps.boxes(part) {
                let bx = ps[part].bounding_box;
                let x = (bx.l + bx.r) / 2;
                if self.column_containing(ps, s, x, y) == NIL {
                    total_width += bx.width();
                }
            }
        }
        total_width
    }

    /// `LegalColumnCandidate`
    pub fn legal_column_candidate(&self, ps: &Parts, s: u32) -> bool {
        let ids = self.parts(ps, s);
        if ids.is_empty() {
            return false;
        }
        let mut any_text_parts = false;
        for (i, &part) in ids.iter().enumerate() {
            if is_text_type(ps[part].blob_type) {
                if !ps.is_legal(part) {
                    return false;
                }
                any_text_parts = true;
            }
            if i + 1 < ids.len() && ps[ids[i + 1]].left_key < ps[part].right_key {
                return false;
            }
        }
        any_text_parts
    }

    /// `Copy(good_only)`
    pub fn copy(&mut self, ps: &mut Parts, s: u32, good_only: bool) -> u32 {
        let copy_parts = ps.new_list();
        for part in self.parts(ps, s) {
            let c = &ps[part];
            if is_text_type(c.blob_type) && (!good_only || c.good_width || c.good_column) {
                let n = ps.shallow_copy(part);
                ps.l.push_back(copy_parts, n);
            }
        }
        if ps.l.empty(copy_parts) {
            return NIL;
        }
        self.new_from_list(ps, copy_parts)
    }

    /// `GetColumnBoxes(y_bottom, y_top)`: column boxes
    pub fn get_column_boxes(&self, ps: &Parts, s: u32, y_bottom: i32, y_top: i32) -> Vec<TBox> {
        self.parts(ps, s)
            .into_iter()
            .map(|p| {
                let c = &ps[p];
                TBox::from_pts(
                    ICoord::new(c.left_at_y(y_top), y_bottom),
                    ICoord::new(c.right_at_y(y_bottom), y_top),
                )
            })
            .collect()
    }

    /// `SpanningType(...)` -> (type, first_col, last_col, first_spanned_col)
    pub fn spanning_type(
        &self,
        ps: &Parts,
        s: u32,
        resolution: i32,
        left: i32,
        right: i32,
        height: i32,
        y: i32,
        left_margin: i32,
        right_margin: i32,
    ) -> (Span, i32, i32, i32) {
        let mut first_col = -1;
        let mut last_col = -1;
        let mut first_spanned_col = -1;
        let mut margin_columns = 0;
        let ids = self.parts(ps, s);
        let n = ids.len();
        let mut col_index = 1;
        let mut i = 0;
        while i < n {
            let part = &ps[ids[i]];
            let at_first = i == 0;
            let at_last = i == n - 1;
            if part.column_contains(left, y) || (at_first && part.column_contains(left + height, y))
            {
                first_col = col_index;
                if part.column_contains(right, y)
                    || (at_last && part.column_contains(right - height, y))
                {
                    last_col = col_index;
                    return (Span::Flowing, first_col, last_col, first_spanned_col);
                }
                if left_margin <= part.left_at_y(y) {
                    first_spanned_col = col_index;
                    margin_columns = 1;
                }
            } else if part.column_contains(right, y)
                || (at_last && part.column_contains(right - height, y))
            {
                if first_col < 0 {
                    first_col = col_index - 1;
                }
                if right_margin >= part.right_at_y(y) {
                    if margin_columns == 0 {
                        first_spanned_col = col_index;
                    }
                    margin_columns += 1;
                }
                last_col = col_index;
                break;
            } else if left < part.left_at_y(y) && right > part.right_at_y(y) {
                if first_col < 0 {
                    first_col = col_index - 1;
                }
                if margin_columns == 0 {
                    first_spanned_col = col_index;
                }
                last_col = col_index;
            } else if right < part.left_at_y(y) {
                last_col = col_index - 1;
                if first_col < 0 {
                    first_col = col_index - 1;
                }
                break;
            }
            i += 1;
            col_index += 2;
        }
        if first_col < 0 {
            first_col = col_index - 1;
        }
        if last_col < 0 {
            last_col = col_index - 1;
        }
        assert!(first_col >= 0 && last_col >= 0 && first_col <= last_col);
        let span = if first_col == last_col
            && ((right - left) as f64) < K_MIN_COLUMN_WIDTH * resolution as f64
        {
            Span::Noise
        } else if margin_columns <= 1 {
            if margin_columns == 1 && n == 1 {
                Span::Heading
            } else {
                Span::Pullout
            }
        } else {
            Span::Heading
        };
        (span, first_col, last_col, first_spanned_col)
    }

    /// `AccumulateColumnWidthsAndGaps`
    pub fn accumulate_column_widths_and_gaps(
        &self,
        ps: &Parts,
        s: u32,
        total_width: &mut i32,
        width_samples: &mut i32,
        total_gap: &mut i32,
        gap_samples: &mut i32,
    ) {
        let ids = self.parts(ps, s);
        for (i, &p) in ids.iter().enumerate() {
            *total_width += ps[p].column_width();
            *width_samples += 1;
            if i + 1 < ids.len() {
                let part_left = ps[p].right_key;
                let part_right = ps[ids[i + 1]].left_key;
                *total_gap += ps[p].key_width(part_left, part_right);
                *gap_samples += 1;
            }
        }
    }

    /// `AddPartition(new_part, it)`
    fn add_partition(&mut self, ps: &mut Parts, s: u32, new_part: u32, it: &mut EIt) {
        self.add_partition_coverage_and_box(ps, s, new_part);
        let new_right = ps[new_part].right_key;
        if ps[it.data()].left_key >= new_right {
            it.add_before_stay_put(&mut ps.l, new_part);
        } else {
            it.add_after_stay_put(&mut ps.l, new_part);
        }
    }
    /// `ComputeCoverage`
    pub fn compute_coverage(&mut self, ps: &Parts, s: u32) {
        {
            let c = &mut self.v[s as usize];
            c.good_column_count = 0;
            c.good_coverage = 0;
            c.bad_coverage = 0;
            c.bounding_box = TBox::NULL;
        }
        for p in self.parts(ps, s) {
            self.add_partition_coverage_and_box(ps, s, p);
        }
    }
    fn add_partition_coverage_and_box(&mut self, ps: &Parts, s: u32, p: u32) {
        let part = &ps[p];
        let c = &mut self.v[s as usize];
        c.bounding_box.add(&part.bounding_box);
        let mut coverage = part.column_width();
        if part.good_width {
            c.good_coverage += coverage;
            c.good_column_count += 2;
        } else {
            if part.blob_type < RegionType::Unknown {
                coverage /= 2;
            }
            if part.good_column {
                c.good_column_count += 1;
            }
            c.bad_coverage += coverage;
        }
    }
}

impl Parts {
    /// `SetPartitionType(resolution, columns)`
    pub fn set_partition_type(&mut self, sets: &Sets, resolution: i32, p: u32, columns: u32) {
        let c = &self.v[p as usize];
        let (span, mut first, mut last, first_spanned) = sets.spanning_type(
            self,
            columns,
            resolution,
            c.bounding_box.l,
            c.bounding_box.r,
            c.bounding_box.height().min(c.bounding_box.width()),
            c.mid_y(),
            c.left_margin,
            c.right_margin,
        );
        let c = &mut self.v[p as usize];
        c.column_set = columns;
        if first < last && span == Span::Pullout && !c.is_line_type() {
            if first_spanned >= 0 {
                first = first_spanned;
                last = first_spanned;
            } else if (first & 1) == 0 {
                last = first;
            } else if (last & 1) == 0 {
                first = last;
            } else {
                first = (first + last) / 2;
                last = first;
            }
        }
        c.first_column = first;
        c.last_column = last;
        c.type_ = c.partition_type(span);
    }
    /// `ColumnRange(resolution, columns, &first_col, &last_col)`
    pub fn column_range(
        &mut self,
        sets: &Sets,
        resolution: i32,
        p: u32,
        columns: u32,
    ) -> (i32, i32) {
        let c = &self.v[p as usize];
        let (span, first, last, _) = sets.spanning_type(
            self,
            columns,
            resolution,
            c.bounding_box.l,
            c.bounding_box.r,
            c.bounding_box.height().min(c.bounding_box.width()),
            c.mid_y(),
            c.left_margin,
            c.right_margin,
        );
        let t = self.v[p as usize].partition_type(span);
        self.v[p as usize].type_ = t;
        (first, last)
    }
}

// ------------------------------------------------------------------ WorkingPartSet
#[derive(Clone, Debug)]
pub struct WorkingPartSet {
    pub column: u32,
    pub latest_part: u32,
    /// ColPartition_LIST
    pub part_set: ListId,
    pub part_it: EIt,
    /// BLOCK_LIST (Heap::ocr.blockl)
    pub completed_blocks: ListId,
    /// TO_BLOCK_LIST (Heap::tbl)
    pub to_blocks: ListId,
}

/// WorkingPartSet arena + WorkingPartSet_LIST links
#[derive(Clone, Debug)]
pub struct WorkSets {
    pub v: Vec<WorkingPartSet>,
    pub l: Links,
}
impl Default for WorkSets {
    fn default() -> Self {
        WorkSets {
            v: Vec::new(),
            l: Links::new(false),
        }
    }
}

impl WorkSets {
    /// `new WorkingPartSet(column)`
    pub fn new_set(&mut self, ps: &mut Parts, h: &mut Heap, column: u32) -> u32 {
        let part_set = ps.new_list();
        let part_it = ps.it(part_set);
        let completed_blocks = h.ocr.blockl.new_list();
        let to_blocks = h.tbl.new_list();
        self.v.push(WorkingPartSet {
            column,
            latest_part: NIL,
            part_set,
            part_it,
            completed_blocks,
            to_blocks,
        });
        self.l.add_elem()
    }

    /// `AddPartition`
    pub fn add_partition(&mut self, ps: &mut Parts, w: u32, part: u32) {
        let partner = ps.singleton_partner(part, true);
        if partner != NIL {
            assert_eq!(ps.singleton_partner(partner, false), part);
        }
        let ws = &mut self.v[w as usize];
        if ws.latest_part == NIL || partner == NIL {
            ws.part_it.move_to_last(&ps.l);
        } else if ps.singleton_partner(ws.latest_part, false) != part {
            ws.part_it.move_to_first(&ps.l);
            while !ws.part_it.at_last(&ps.l) && ws.part_it.data() != partner {
                ws.part_it.forward(&ps.l);
            }
        }
        ws.part_it.add_after_then_move(&mut ps.l, part);
        ws.latest_part = part;
    }

    /// `ExtractCompletedBlocks`
    pub fn extract_completed_blocks(
        &mut self,
        ps: &mut Parts,
        h: &mut Heap,
        w: u32,
        bleft: ICoord,
        tright: ICoord,
        resolution: i32,
        used_parts: ListId,
        blocks: ListId,
        to_blocks: ListId,
    ) {
        self.make_blocks(ps, h, w, bleft, tright, resolution, used_parts);
        let (cb, tb) = (
            self.v[w as usize].completed_blocks,
            self.v[w as usize].to_blocks,
        );
        let mut bit = EIt::new(&h.ocr.blockl, blocks);
        bit.move_to_last(&h.ocr.blockl);
        bit.add_list_after(&mut h.ocr.blockl, cb);
        let mut tit = EIt::new(&h.tbl, to_blocks);
        tit.move_to_last(&h.tbl);
        tit.add_list_after(&mut h.tbl, tb);
    }

    /// `InsertCompletedBlocks`
    pub fn insert_completed_blocks(
        &mut self,
        h: &mut Heap,
        w: u32,
        blocks: ListId,
        to_blocks: ListId,
    ) {
        let (cb, tb) = (
            self.v[w as usize].completed_blocks,
            self.v[w as usize].to_blocks,
        );
        let mut bit = EIt::new(&h.ocr.blockl, cb);
        bit.add_list_before(&mut h.ocr.blockl, blocks);
        let mut tit = EIt::new(&h.tbl, tb);
        tit.add_list_before(&mut h.tbl, to_blocks);
    }

    /// `MakeBlocks`
    fn make_blocks(
        &mut self,
        ps: &mut Parts,
        h: &mut Heap,
        w: u32,
        bleft: ICoord,
        tright: ICoord,
        resolution: i32,
        used_parts: ListId,
    ) {
        let mut part_it = self.v[w as usize].part_it;
        part_it.move_to_first(&ps.l);
        while !part_it.empty(&ps.l) {
            let block_parts = ps.new_list();
            let mut block_it = ps.it(block_parts);
            let mut text_block = false;
            loop {
                let part = part_it.extract(&mut ps.l);
                if ps[part].blob_type == RegionType::Unknown
                    || (ps[part].is_text_type() && ps[part].type_ != PolyType::Table)
                {
                    text_block = true;
                }
                ps[part].working_set = NIL;
                part_it.forward(&ps.l);
                block_it.add_after_then_move(&mut ps.l, part);
                let mut next_part = ps.singleton_partner(part, false);
                if part_it.empty(&ps.l) || next_part != part_it.data() {
                    next_part = NIL;
                }
                if next_part == NIL && !part_it.empty(&ps.l) {
                    let next_block_part = part_it.data();
                    let part_box = ps[part].bounding_box;
                    let next_box = ps[next_block_part].bounding_box;
                    let (t, nt) = (ps[part].type_, ps[next_block_part].type_);
                    if ColPartition::types_similar(t, nt)
                        && !ps[part].is_line_type()
                        && !ps[next_block_part].is_line_type()
                        && next_box.b <= part_box.t
                        && (text_block || part_box.b <= next_box.t)
                    {
                        next_part = next_block_part;
                    }
                }
                if !(!part_it.empty(&ps.l) && next_part != NIL) {
                    break;
                }
            }
            let (cb, tb) = (
                self.v[w as usize].completed_blocks,
                self.v[w as usize].to_blocks,
            );
            if !text_block {
                let to_block = make_block(ps, h, bleft, tright, block_parts, used_parts);
                if to_block != NIL {
                    h.tbl.push_back(tb, to_block);
                    let blk = h.to_blocks[to_block as usize].block;
                    h.ocr.blockl.push_back(cb, blk);
                }
            } else {
                line_spacing_blocks(
                    ps,
                    h,
                    bleft,
                    tright,
                    resolution,
                    block_parts,
                    used_parts,
                    cb,
                    tb,
                );
            }
        }
        let ws = &mut self.v[w as usize];
        ws.part_it = ps.it(ws.part_set);
        ws.latest_part = NIL;
        assert_eq!(
            h.ocr.blockl.length(ws.completed_blocks),
            h.tbl.length(ws.to_blocks)
        );
    }
}

impl Parts {
    /// `AddToWorkingSet(bleft, tright, resolution, used_parts, working_sets)`
    pub fn add_to_working_set(
        &mut self,
        ws: &mut WorkSets,
        h: &mut Heap,
        p: u32,
        bleft: ICoord,
        tright: ICoord,
        resolution: i32,
        used_parts: ListId,
        working_sets: ListId,
    ) {
        if self.v[p as usize].block_owned {
            return;
        }
        self.v[p as usize].block_owned = true;
        let partner = self.singleton_partner(p, true);
        if partner != NIL && self.v[partner as usize].working_set != NIL {
            let w = self.v[partner as usize].working_set;
            self.v[p as usize].working_set = w;
            ws.add_partition(self, w, p);
            return;
        }
        let mut it = EIt::new(&ws.l, working_sets);
        it.move_to_first(&ws.l);
        let mut col_index = 0;
        it.mark_cycle_pt();
        let first_column = self.v[p as usize].first_column;
        let last_column = self.v[p as usize].last_column;
        while !it.cycled_list(&ws.l) && col_index != first_column {
            it.forward(&ws.l);
            col_index += 1;
        }
        assert!(
            !it.cycled_list(&ws.l),
            "AddToWorkingSet: target column not found"
        );
        let work_set = it.data();
        if !it.cycled_list(&ws.l)
            && last_column != first_column
            && !self.v[p as usize].is_pullout_type()
        {
            let completed_blocks = h.ocr.blockl.new_list();
            let to_blocks = h.tbl.new_list();
            while !it.cycled_list(&ws.l) && col_index <= last_column {
                let end_set = it.data();
                ws.extract_completed_blocks(
                    self,
                    h,
                    end_set,
                    bleft,
                    tright,
                    resolution,
                    used_parts,
                    completed_blocks,
                    to_blocks,
                );
                it.forward(&ws.l);
                col_index += 1;
            }
            ws.insert_completed_blocks(h, work_set, completed_blocks, to_blocks);
        }
        self.v[p as usize].working_set = work_set;
        ws.add_partition(self, work_set, p);
    }
}

impl Sets {
    /// `ChangeWorkColumns(bleft, tright, resolution, used_parts, working_set_list)`
    pub fn change_work_columns(
        &self,
        ps: &mut Parts,
        ws: &mut WorkSets,
        h: &mut Heap,
        s: u32,
        bleft: ICoord,
        tright: ICoord,
        resolution: i32,
        used_parts: ListId,
        working_set_list: ListId,
    ) {
        let work_src = ws.l.new_list();
        let mut src_it = EIt::new(&ws.l, work_src);
        src_it.add_list_after(&mut ws.l, working_set_list);
        src_it.move_to_first(&ws.l);
        let mut dest_it = EIt::new(&ws.l, working_set_list);
        let completed_blocks = h.ocr.blockl.new_list();
        let to_blocks = h.tbl.new_list();
        let mut first_new_set = NIL;
        for column in self.parts(ps, s) {
            loop {
                if src_it.empty(&ws.l) {
                    break;
                }
                let working_set = src_it.data();
                let wc = ws.v[working_set as usize].column;
                if !(wc == NIL || ps[wc].right_key <= ps[column].left_key) {
                    break;
                }
                src_it.extract(&mut ws.l);
                ws.extract_completed_blocks(
                    ps,
                    h,
                    working_set,
                    bleft,
                    tright,
                    resolution,
                    used_parts,
                    completed_blocks,
                    to_blocks,
                );
                src_it.forward(&ws.l);
            }
            let nw = ws.new_set(ps, h, NIL);
            dest_it.add_after_then_move(&mut ws.l, nw);
            if first_new_set == NIL {
                first_new_set = nw;
            }
            let working_set = if src_it.empty(&ws.l) {
                NIL
            } else {
                src_it.data()
            };
            if working_set != NIL
                && ps[ws.v[working_set as usize].column].matching_columns(&ps[column])
            {
                ws.v[working_set as usize].column = column;
                let e = src_it.extract(&mut ws.l);
                dest_it.add_after_then_move(&mut ws.l, e);
                src_it.forward(&ws.l);
                ws.insert_completed_blocks(h, first_new_set, completed_blocks, to_blocks);
                first_new_set = NIL;
            } else {
                let nw = ws.new_set(ps, h, column);
                dest_it.add_after_then_move(&mut ws.l, nw);
            }
        }
        while !src_it.empty(&ws.l) {
            let working_set = src_it.extract(&mut ws.l);
            ws.extract_completed_blocks(
                ps,
                h,
                working_set,
                bleft,
                tright,
                resolution,
                used_parts,
                completed_blocks,
                to_blocks,
            );
            src_it.forward(&ws.l);
        }
        let nw = ws.new_set(ps, h, NIL);
        dest_it.add_after_then_move(&mut ws.l, nw);
        if first_new_set == NIL {
            first_new_set = nw;
        }
        ws.insert_completed_blocks(h, first_new_set, completed_blocks, to_blocks);
    }
}

// ------------------------------------------------------------------ block generation
/// `ClipCoord`
fn clip_coord(bleft: ICoord, tright: ICoord, pos: &mut ICoord) {
    if pos.x < bleft.x {
        pos.x = bleft.x;
    }
    if pos.x > tright.x {
        pos.x = tright.x;
    }
    if pos.y < bleft.y {
        pos.y = bleft.y;
    }
    if pos.y > tright.y {
        pos.y = tright.y;
    }
}

/// `POLY_BLOCK(ICOORDELT_LIST*, type)`: bounding box from the corner points
pub fn poly_block_from_points(pts: Vec<ICoord>, kind: PolyType) -> PolyBlock {
    let mut botleft = pts[0];
    let mut topright = botleft;
    for p in &pts {
        if p.x < botleft.x {
            botleft.x = p.x;
        }
        if p.y < botleft.y {
            botleft.y = p.y;
        }
        if p.x > topright.x {
            topright.x = p.x;
        }
        if p.y > topright.y {
            topright.y = p.y;
        }
    }
    PolyBlock {
        pts,
        kind,
        bx: TBox::from_pts(botleft, topright),
    }
}
/// `POLY_BLOCK(TBOX, type)`
pub fn poly_block_from_box(b: &TBox, kind: PolyType) -> PolyBlock {
    poly_block_from_points(
        vec![
            ICoord::new(b.l, b.t),
            ICoord::new(b.l, b.b),
            ICoord::new(b.r, b.b),
            ICoord::new(b.r, b.t),
        ],
        kind,
    )
}

/// `MoveBlobsToBlock(vertical_text, line_spacing, block, block_parts, used_parts)` -> TO_BLOCK (NIL = none)
fn move_blobs_to_block(
    ps: &mut Parts,
    h: &mut Heap,
    vertical_text: bool,
    mut line_spacing: i32,
    block: u32,
    block_parts: ListId,
    used_parts: ListId,
) -> u32 {
    let block_box = h.ocr.blocks[block as usize].bx;
    let mut sizes = Stats::new(0, block_box.width().max(block_box.height()) - 1);
    let text_type = h.ocr.blocks[block as usize]
        .poly
        .as_ref()
        .is_none_or(|p| p.kind.is_text());
    let to_block = h.new_to_block(block);
    let blobs = h.to_blocks[to_block as usize].blobs;
    let mut blob_it = EIt::new(&h.bbl, blobs);
    let mut it = ps.it(block_parts);
    it.move_to_first(&ps.l);
    while !it.empty(&ps.l) {
        let part = it.extract(&mut ps.l);
        let bl = ps[part].boxes;
        let ids = ps.cl.items(bl);
        ps.cl.clear(bl);
        for bblob in ids {
            assert_eq!(
                h.bb[bblob as usize].owner, part,
                "Ownership incorrect for blob"
            );
            assert!(!text_type || h.bb[bblob as usize].region_type >= RegionType::Unknown);
            let bx = h.bb[bblob as usize].bx;
            if vertical_text {
                sizes.add(bx.width(), 1);
            } else {
                sizes.add(bx.height(), 1);
            }
            blob_it.add_after_then_move(&mut h.bbl, bblob);
        }
        ps.l.push_back(used_parts, part);
        it.forward(&ps.l);
    }
    if text_type && blob_it.empty(&h.bbl) {
        return NIL;
    }
    let tb = &mut h.to_blocks[to_block as usize];
    tb.line_size = sizes.median() as f32;
    if vertical_text {
        let block_width = block_box.width();
        if block_width < line_spacing {
            line_spacing = block_width;
        }
        tb.line_spacing = line_spacing as f32;
        tb.max_blob_size = (block_width + 1) as f32;
    } else {
        let block_height = block_box.height();
        if block_height < line_spacing {
            line_spacing = block_height;
        }
        tb.line_spacing = line_spacing as f32;
        tb.max_blob_size = (block_height + 1) as f32;
    }
    to_block
}

/// `ColPartition::MakeBlock(bleft, tright, block_parts, used_parts)`
pub fn make_block(
    ps: &mut Parts,
    h: &mut Heap,
    bleft: ICoord,
    tright: ICoord,
    block_parts: ListId,
    used_parts: ListId,
) -> u32 {
    if ps.l.empty(block_parts) {
        return NIL;
    }
    ps.list_sort(block_parts, ColPartition::sort_by_bbox);
    let mut it = ps.it(block_parts);
    let part = it.data();
    let kind = ps[part].type_;
    if kind == PolyType::VerticalText {
        return make_vertical_text_block(ps, h, block_parts, used_parts);
    }
    let mut line_spacing = ps[part].bottom_spacing;
    if line_spacing < ps[part].median_height {
        line_spacing = ps[part].bounding_box.height();
    }
    let mut vertices = Vec::new();
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (i32::MAX, -i32::MAX, i32::MAX, -i32::MAX);
    let mut iteration = 0;
    loop {
        let (mut start, mut end) = if iteration == 0 {
            ps.left_edge_run(&mut it)
        } else {
            ps.right_edge_run(&mut it)
        };
        clip_coord(bleft, tright, &mut start);
        clip_coord(bleft, tright, &mut end);
        vertices.push(start);
        vertices.push(end);
        for v in [start, end] {
            min_x = min_x.min(v.x);
            max_x = max_x.max(v.x);
            min_y = min_y.min(v.y);
            max_y = max_y.max(v.y);
        }
        if (iteration == 0 && it.at_first(&ps.l)) || (iteration == 1 && it.at_last(&ps.l)) {
            iteration += 1;
            it.move_to_last(&ps.l);
        }
        if iteration >= 2 {
            break;
        }
    }
    let block = h.new_block(TBox::from_pts(
        ICoord::new(min_x, min_y),
        ICoord::new(max_x, max_y),
    ));
    h.ocr.blocks[block as usize].poly = Some(poly_block_from_points(vertices, kind));
    move_blobs_to_block(ps, h, false, line_spacing, block, block_parts, used_parts)
}

/// `ColPartition::MakeVerticalTextBlock`
pub fn make_vertical_text_block(
    ps: &mut Parts,
    h: &mut Heap,
    block_parts: ListId,
    used_parts: ListId,
) -> u32 {
    if ps.l.empty(block_parts) {
        return NIL;
    }
    let ids = ps.l.ids(block_parts);
    let part = ids[0];
    let mut block_box = ps[part].bounding_box;
    let line_spacing = block_box.width();
    let kind = ps[part].type_;
    for &p in &ids {
        block_box.add(&ps[p].bounding_box);
    }
    let block = h.new_block(block_box);
    h.ocr.blocks[block as usize].poly = Some(poly_block_from_box(&block_box, kind));
    move_blobs_to_block(ps, h, true, line_spacing, block, block_parts, used_parts)
}

/// `ColPartition::LineSpacingBlocks`
pub fn line_spacing_blocks(
    ps: &mut Parts,
    h: &mut Heap,
    bleft: ICoord,
    tright: ICoord,
    resolution: i32,
    block_parts: ListId,
    used_parts: ListId,
    completed_blocks: ListId,
    to_blocks: ListId,
) {
    let page_height = tright.y - bleft.y;
    let ids = ps.l.ids(block_parts);
    let mut part_count = 0;
    let mut max_line_height = 0;
    for (i, &part) in ids.iter().enumerate() {
        assert!(!ps.is_empty(part));
        let pb = ps[part].bounding_box;
        let mut side_steps = Stats::new(0, pb.height() - 1);
        if pb.height() > max_line_height {
            max_line_height = pb.height();
        }
        let blobs = ps.boxes(part);
        let mut prev_bottom = h.bb[blobs[0] as usize].bx.b;
        for &b in &blobs[1..] {
            let bottom = h.bb[b as usize].bx.b;
            let step = (bottom - prev_bottom).abs();
            side_steps.add(step, 1);
            prev_bottom = bottom;
        }
        ps[part].side_step = (side_steps.median() + 0.5) as i32;
        if i + 1 < ids.len() {
            let next = ids[i + 1];
            ps[part].bottom_spacing = ps[part].median_bottom - ps[next].median_bottom;
            ps[part].top_spacing = ps[part].median_top - ps[next].median_top;
        } else {
            ps[part].bottom_spacing = page_height;
            ps[part].top_spacing = page_height;
        }
        part_count += 1;
    }
    if part_count == 0 {
        return;
    }
    ps.smooth_spacings(resolution, page_height, block_parts);
    let spacing_parts = ps.new_list();
    let mut sp_block_it = ps.it(spacing_parts);
    let same_block_threshold = (max_line_height as f64 * K_MAX_SAME_BLOCK_LINE_SPACING) as i32;
    let mut it = ps.it(block_parts);
    it.mark_cycle_pt();
    while !it.empty(&ps.l) {
        let part = it.extract(&mut ps.l);
        sp_block_it.add_to_end(&mut ps.l, part);
        it.forward(&ps.l);
        if it.empty(&ps.l)
            || ps[part].bottom_spacing > same_block_threshold
            || !ps[part].spacings_equal(&ps[it.data()], resolution)
        {
            if !it.empty(&ps.l) && ps[part].bottom_spacing <= same_block_threshold {
                let next_part = it.data();
                let third_part = if it.at_last(&ps.l) {
                    NIL
                } else {
                    it.data_relative(&ps.l, 1)
                };
                let (pc, nc) = (&ps[part], &ps[next_part]);
                if pc.sizes_similar(nc)
                    && nc.median_height as f64 * K_MAX_SAME_BLOCK_LINE_SPACING
                        > pc.bottom_spacing as f64
                    && pc.median_height as f64 * K_MAX_SAME_BLOCK_LINE_SPACING
                        > pc.top_spacing as f64
                {
                    let cond = third_part == NIL || {
                        let tc = &ps[third_part];
                        !nc.sizes_similar(tc)
                            || tc.median_height as f64 * K_MAX_SAME_BLOCK_LINE_SPACING
                                <= nc.bottom_spacing as f64
                            || nc.median_height as f64 * K_MAX_SAME_BLOCK_LINE_SPACING
                                <= nc.top_spacing as f64
                            || nc.bottom_spacing > pc.bottom_spacing
                    };
                    if cond {
                        let e = it.extract(&mut ps.l);
                        sp_block_it.add_to_end(&mut ps.l, e);
                        it.forward(&ps.l);
                    }
                }
            }
            let to_block = make_block(ps, h, bleft, tright, spacing_parts, used_parts);
            if to_block != NIL {
                h.tbl.push_back(to_blocks, to_block);
                let blk = h.to_blocks[to_block as usize].block;
                h.ocr.blockl.push_back(completed_blocks, blk);
            }
            sp_block_it = ps.it(spacing_parts);
        }
    }
}

impl Parts {
    /// `MakeToRow`: TO_ROW from the partition's blobs (NIL = empty)
    pub fn make_to_row(&mut self, h: &mut Heap, p: u32) -> u32 {
        let line_size = if self.v[p as usize].is_vertical_type() {
            self.v[p as usize].median_width
        } else {
            self.v[p as usize].median_height
        };
        let bl = self.v[p as usize].boxes;
        let ids = self.cl.items(bl);
        self.cl.clear(bl);
        let mut row = NIL;
        for blob in ids {
            let bx = h.bb[blob as usize].bx;
            if row == NIL {
                row = h.new_row(blob, bx.t as f32, bx.b as f32, line_size as f32);
            } else {
                h.row_add_blob(row, blob, bx.t as f32, bx.b as f32, line_size as f32);
            }
        }
        row
    }
}
