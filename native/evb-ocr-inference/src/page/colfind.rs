// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/colfind.cpp, src/ccmain/pagesegmain.cpp
//   (C) Copyright 2007, Google Inc.
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! colfind.cpp + pagesegmain.cpp (AutoPageSeg / SetupPageSegAndDetectOrientation) port:
//! ColumnFinder — column finding, partition (ColPartition) production and BLOCK/TO_BLOCK conversion.
//!
//! OSD (PSM 0/1 orientation detection) and equation detection (legacy) are absent: `osd_orientation` = 0,
//! `equation_detect_` = nullptr (same as LSTM-only Tesseract).
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::blobbox::{BlobNBox, FlowType, Heap, RegionType};
use super::ccnontextdetect;
use super::colpart::{ColPartition, Parts};
use super::colpartgrid::PartGrid;
use super::colpartset::{Sets, WorkSets};
use super::denorm::Denorm;
use super::elist::{EIt, ListId, NIL};
use super::geom::{FCoord, ICoord, Stats, TBox};
use super::ocr::PolyType;
use super::outline::Bitmap;
use super::strokewidth::StrokeWidth;
use super::tabfind::{TabFind, common_width};
use super::tablefind::TableFinder;
use super::tabvector::TabVectors;
use super::textlineprojection::TextlineProjection;
use super::textord::psm;

const K_MAX_INCOMPATIBLE_COLUMN_COUNT: i32 = 2;
const K_HORIZONTAL_GAP_MERGE_FRACTION: f64 = 0.5;
const K_MIN_GUTTER_WIDTH_GRID: f64 = 0.5;
const K_MAX_DIST_TO_PART_SIZE_RATIO: f64 = 1.5;
/// textord_tabfind_find_tables
const TEXTORD_TABFIND_FIND_TABLES: bool = true;
/// textord_tabfind_aligned_gap_fraction
pub const TEXTORD_TABFIND_ALIGNED_GAP_FRACTION: f64 = 0.75;
/// textord_tabfind_vertical_text_ratio
pub const TEXTORD_TABFIND_VERTICAL_TEXT_RATIO: f64 = 0.5;
/// kMinCredibleResolution / kMaxCredibleResolution / kResolutionEstimationFactor
pub const K_MIN_CREDIBLE_RESOLUTION: i32 = 70;
pub const K_MAX_CREDIBLE_RESOLUTION: i32 = 2400;
pub const K_RESOLUTION_ESTIMATION_FACTOR: f64 = 10.0;

/// ColumnFinder state
pub struct ColumnFinder {
    /// TabFind base (blob grid + tab vectors)
    pub tf: TabFind,
    pub cjk_script: bool,
    pub min_gutter_width: i32,
    pub mean_column_gap: i32,
    pub tabfind_aligned_gap_fraction: f64,
    pub deskew: FCoord,
    pub reskew: FCoord,
    pub rotation: FCoord,
    pub rerotate: FCoord,
    pub text_rotation: FCoord,
    /// horizontal_lines_ (inside tf.tvs)
    pub horizontal_lines: ListId,
    /// best_columns_ (ColPartitionSet per line; NIL = none)
    pub best_columns: Vec<u32>,
    pub stroke_width: Option<StrokeWidth>,
    pub part_grid: PartGrid,
    /// packed (1 bit per pixel)
    pub nontext_map: Option<super::pbits::PBits>,
    pub projection: TextlineProjection,
    pub denorm: Denorm,
    /// column_sets_ (PartSetVector)
    pub column_sets: Vec<u32>,
    /// good_parts_ / big_parts_ / noise_parts_ (ColPartition_LIST)
    pub good_parts: ListId,
    pub big_parts: ListId,
    pub noise_parts: ListId,
    /// image_bblobs_ (BLOBNBOX_LIST)
    pub image_bblobs: ListId,
    pub ps: Parts,
    pub sets: Sets,
    pub ws: WorkSets,
    /// `tprintf` collector ("Empty page!!"; see `LayoutParams::messages`)
    pub messages: Option<super::lparams::Messages>,
}

impl ColumnFinder {
    /// `ColumnFinder(gridsize, bleft, tright, resolution, cjk_script, aligned_gap_fraction, vlines, hlines, vertical_x, vertical_y)`
    pub fn new(
        h: &mut Heap,
        gridsize: i32,
        bleft: ICoord,
        tright: ICoord,
        resolution: i32,
        cjk_script: bool,
        aligned_gap_fraction: f64,
        mut tvs: TabVectors,
        vlines: ListId,
        hlines: ListId,
        vertical_x: i32,
        vertical_y: i32,
    ) -> ColumnFinder {
        let horizontal_lines = tvs.new_list();
        EIt::new(&tvs.l, horizontal_lines).add_list_after(&mut tvs.l, hlines);
        let tf = TabFind::new(
            gridsize, bleft, tright, tvs, vlines, vertical_x, vertical_y, resolution, &h.bb,
        );
        let mut ps = Parts::new();
        let good_parts = ps.new_list();
        let big_parts = ps.new_list();
        let noise_parts = ps.new_list();
        let image_bblobs = h.bbl.new_list();
        ColumnFinder {
            messages: None,
            tf,
            cjk_script,
            min_gutter_width: (K_MIN_GUTTER_WIDTH_GRID * gridsize as f64) as i32,
            mean_column_gap: tright.x - bleft.x,
            tabfind_aligned_gap_fraction: aligned_gap_fraction,
            deskew: FCoord::new(0.0, 0.0),
            reskew: FCoord::new(1.0, 0.0),
            rotation: FCoord::new(1.0, 0.0),
            rerotate: FCoord::new(1.0, 0.0),
            text_rotation: FCoord::new(0.0, 0.0),
            horizontal_lines,
            best_columns: Vec::new(),
            stroke_width: None,
            part_grid: PartGrid::new(gridsize, bleft, tright),
            nontext_map: None,
            projection: TextlineProjection::new(resolution),
            denorm: Denorm::default(),
            column_sets: Vec::new(),
            good_parts,
            big_parts,
            noise_parts,
            image_bblobs,
            ps,
            sets: Sets::default(),
            ws: WorkSets::default(),
        }
    }

    pub fn gridsize(&self) -> i32 {
        self.tf.gridsize()
    }
    pub fn bleft(&self) -> ICoord {
        self.tf.bleft()
    }
    pub fn tright(&self) -> ICoord {
        self.tf.tright()
    }
    pub fn gridheight(&self) -> i32 {
        self.tf.grid().gridheight()
    }
    pub fn resolution(&self) -> i32 {
        self.tf.resolution
    }

    /// `SetupAndFilterNoise(pageseg_mode, photo_mask_pix, input_block)`
    pub fn setup_and_filter_noise(
        &mut self,
        h: &mut Heap,
        pageseg_mode: i32,
        photo_mask_pix: &mut super::pbits::PBits,
        tb: u32,
    ) {
        let (gs, bl, tr) = (self.gridsize(), self.bleft(), self.tright());
        self.part_grid.init(gs, bl, tr);
        self.stroke_width = Some(StrokeWidth::new(gs, bl, tr));
        self.min_gutter_width = (K_MIN_GUTTER_WIDTH_GRID * gs as f64) as i32;
        h.re_set_and_re_filter_blobs(tb);
        self.tf.set_block_rule_edges(h, tb);
        self.nontext_map = None;
        let sw = self.stroke_width.as_mut().unwrap();
        sw.set_neighbours_on_medium_blobs(h, tb);
        self.nontext_map = Some(ccnontextdetect::compute_non_text_mask(
            h,
            gs,
            bl,
            tr,
            photo_mask_pix,
            tb,
        ));
        let sw = self.stroke_width.as_mut().unwrap();
        sw.find_textline_direction_and_fix_broken_cjk(h, pageseg_mode, self.cjk_script, tb);
        sw.clear();
    }

    /// `CorrectOrientation(block, vertical_text_lines, recognition_rotation)`
    pub fn correct_orientation(
        &mut self,
        h: &mut Heap,
        tb: u32,
        mut vertical_text_lines: bool,
        recognition_rotation: i32,
    ) {
        let anticlockwise90 = FCoord::new(0.0, 1.0);
        let clockwise90 = FCoord::new(0.0, -1.0);
        let rotation180 = FCoord::new(-1.0, 0.0);
        let norotation = FCoord::new(1.0, 0.0);
        self.text_rotation = norotation;
        self.rotation = norotation;
        if recognition_rotation == 1 {
            self.rotation = anticlockwise90;
        } else if recognition_rotation == 2 {
            self.rotation = rotation180;
        } else if recognition_rotation == 3 {
            self.rotation = clockwise90;
        }
        if recognition_rotation & 1 != 0 {
            vertical_text_lines = !vertical_text_lines;
        }
        if vertical_text_lines {
            self.rotation.rotate(anticlockwise90);
            self.text_rotation.rotate(clockwise90);
        }
        self.rerotate = FCoord::new(self.rotation.x, -self.rotation.y);
        if self.rotation.x != 1.0 || self.rotation.y != 0.0 {
            let t = &h.to_blocks[tb as usize];
            let lists = [t.large_blobs, t.blobs, t.small_blobs, t.noise_blobs];
            for l in lists {
                TabFind::rotate_blob_list(h, self.rotation, l);
            }
            let rot = self.rotation;
            let hl = self.horizontal_lines;
            let mut mgw = self.min_gutter_width;
            self.tf.reset_for_vertical_text(rot, hl, &mut mgw);
            self.min_gutter_width = mgw;
            let (gs, bl, tr) = (self.gridsize(), self.bleft(), self.tright());
            self.part_grid.init(gs, bl, tr);
            h.re_set_and_re_filter_blobs(tb);
            self.tf.set_block_rule_edges(h, tb);
            let rr = self.rerotate;
            self.stroke_width.as_mut().unwrap().correct_for_rotation(
                h,
                rr,
                &mut self.ps,
                &mut self.part_grid,
            );
        }
        assert!(self.denorm.layers.is_empty());
        self.denorm = Denorm::new(Some(self.rotation));
    }

    /// `FindBlocks(pageseg_mode, input_block, photo_mask_pix, thresholds, grey, pixa_debug, blocks,
    /// diacritic_blobs, to_blocks)`: the blocks are added to the `blocks` (BLOCK_LIST) and `to_blocks` (TO_BLOCK_LIST)
    /// lists. Returns 0 (an empty page is also 0).
    pub fn find_blocks(
        &mut self,
        h: &mut Heap,
        pageseg_mode: i32,
        tb: u32,
        photo_mask_pix: &mut super::pbits::PBits,
        blocks: ListId,
        diacritic_blobs: Option<ListId>,
        to_blocks: ListId,
    ) -> i32 {
        // photo_mask_pix |= nontext_map_
        if let Some(nm) = self.nontext_map.as_ref() {
            photo_mask_pix.or_in_place(nm);
        }
        {
            let sw = self.stroke_width.as_mut().unwrap();
            sw.find_leader_partitions(h, tb, &mut self.ps, &mut self.part_grid);
            sw.remove_line_residue(h, &mut self.ps, self.big_parts);
        }
        let mgw = self.min_gutter_width;
        let frac = self.tabfind_aligned_gap_fraction;
        self.tf.find_initial_tab_vectors(h, None, mgw, frac, tb);
        self.tf.set_block_rule_edges(h, tb);
        {
            let nm = self.nontext_map.as_ref().unwrap();
            let sw = self.stroke_width.as_mut().unwrap();
            let rr = self.rerotate;
            sw.grade_blobs_into_partitions(
                h,
                pageseg_mode,
                rr,
                tb,
                nm,
                &self.denorm,
                self.cjk_script,
                &mut self.projection,
                diacritic_blobs,
                &mut self.ps,
                &mut self.part_grid,
                self.big_parts,
            );
        }
        // GradeBlobsIntoPartitions: if noise was found and moved to the diacritic list (PFR_NOISE)
        if let (Some(m), Some(db)) = (&self.messages, diacritic_blobs)
            && !h.bbl.empty(db)
        {
            m.push(format!("Detected {} diacritics", h.bbl.length(db)));
        }
        if !psm::sparse(pageseg_mode) {
            super::imagefind::find_image_partitions(
                h,
                photo_mask_pix,
                self.rotation,
                self.rerotate,
                &mut self.ps,
                &mut self.part_grid,
                self.big_parts,
            );
            super::imagefind::transfer_image_parts_to_image_mask(
                h,
                self.rerotate,
                &mut self.ps,
                &mut self.part_grid,
                photo_mask_pix,
            );
            super::imagefind::find_image_partitions(
                h,
                photo_mask_pix,
                self.rotation,
                self.rerotate,
                &mut self.ps,
                &mut self.part_grid,
                self.big_parts,
            );
        }
        let ib = self.image_bblobs;
        self.part_grid.retype_blobs(&mut self.ps, h, ib);
        self.tf.tidy_blobs(h, tb);
        self.tf.reset();
        for p in self.ps.list_ids(self.big_parts) {
            self.ps.disown_boxes_no_assert(&mut h.bb, p);
        }
        // big_parts_.clear(): the partitions are deleted
        for p in self.ps.list_ids(self.big_parts) {
            self.ps.delete_part(p);
        }
        self.ps.l.clear(self.big_parts);
        self.stroke_width = None;
        // input_block->ComputeEdgeOffsets(thresholds, grey): affects only legacy features (unused in LSTM)
        let input_is_rtl = h.ocr.blocks[h.to_blocks[tb as usize].block as usize].right_to_left;
        if input_is_rtl {
            self.tf.reflect_in_y_axis();
            self.reflect_for_rtl(h, tb);
            self.part_grid.reflect_in_y_axis(&mut self.ps, &h.bb);
        }
        if !psm::sparse(pageseg_mode) {
            if !psm::col_find_enabled(pageseg_mode) {
                let (d, r) = self.tf.dont_find_tab_vectors(h, ib, tb);
                self.deskew = d;
                self.reskew = r;
            } else {
                self.tf.set_block_rule_edges(h, tb);
                let hl = self.horizontal_lines;
                match self.tf.find_tab_vectors(
                    h,
                    &mut self.ps,
                    &mut self.part_grid,
                    hl,
                    ib,
                    tb,
                    mgw,
                    frac,
                ) {
                    Some((d, r)) => {
                        self.deskew = d;
                        self.reskew = r;
                    }
                    None => {
                        // Deskew failed: deskew_ is still computed by ComputeDeskewVectors (in C++ the
                        // FindTabVectors return value is ignored); here deskew/reskew are the computed values.
                        let vs = self.tf.vertical_skew;
                        let length = (vs.dot(vs) as f64).sqrt();
                        self.deskew = FCoord::new(
                            (vs.y as f64 / length) as f32,
                            (vs.x as f64 / length) as f32,
                        );
                        self.reskew = FCoord::new(self.deskew.x, -self.deskew.y);
                    }
                }
                self.denorm.push(Some(self.deskew), 1.0, 1.0);
            }
            self.tf.set_block_rule_edges(h, tb);
            self.tf.set_tab_stops(&mut self.ps, &self.part_grid);
            if !self.make_columns(false) {
                if let Some(m) = &self.messages {
                    m.push("Empty page!!");
                }
                self.part_grid.delete_parts(&mut self.ps, &mut h.bb);
                return 0;
            }
            self.tf.ab.grid.clear();
            self.tf.insert_blobs_to_grid(h, false, false, ib, None);
            let blobs = h.to_blocks[tb as usize].blobs;
            self.tf.insert_blobs_to_grid(h, true, true, blobs, None);
            let bc = self.best_columns.clone();
            self.part_grid
                .grid_find_margins(&mut self.ps, &self.sets, Some(&bc));
            self.grid_split_partitions(h);
            self.part_grid
                .grid_find_margins(&mut self.ps, &self.sets, Some(&bc));
            self.grid_merge_partitions(h);
            self.insert_remaining_noise(h, tb);
            self.grid_insert_hline_partitions();
            self.grid_insert_vline_partitions();
            self.part_grid
                .grid_find_margins(&mut self.ps, &self.sets, Some(&bc));
            self.set_partition_types();
        }
        if !psm::sparse(pageseg_mode) {
            if TEXTORD_TABFIND_FIND_TABLES {
                let mut table_finder = TableFinder::new();
                table_finder.init(self.gridsize(), self.bleft(), self.tright());
                table_finder.set_resolution(self.resolution());
                table_finder.set_left_to_right_language(!input_is_rtl);
                table_finder.insert_clean_partitions(h, &mut self.ps, &mut self.part_grid);
                let cw = self.tf.column_widths.clone();
                let bc = self.best_columns.clone();
                table_finder.locate_tables(
                    h,
                    &mut self.ps,
                    &mut self.sets,
                    &mut self.part_grid,
                    &bc,
                    &|w| common_width(&cw, w),
                );
            }
            self.grid_remove_underline_partitions();
            self.part_grid.delete_unknown_parts(&mut self.ps, h, tb);
            self.part_grid.find_partition_partners_all(&mut self.ps);
            self.part_grid.find_figure_captions(&mut self.ps, &mut h.bb);
            self.part_grid
                .refine_partition_partners(&mut self.ps, &mut h.bb, true);
            self.smooth_partner_runs();
        }
        self.release_blobs_and_cleanup_unused(h, tb);
        if psm::sparse(pageseg_mode) {
            self.part_grid
                .extract_partitions_as_blocks(&mut self.ps, h, blocks, to_blocks);
        } else {
            self.transform_to_blocks(h, blocks, to_blocks);
        }
        self.rotate_and_reskew_blocks(h, input_is_rtl, to_blocks);
        0
    }

    /// `GetDeskewVectors(deskew, reskew)`
    pub fn get_deskew_vectors(&self) -> (FCoord, FCoord) {
        let reskew = self.reskew;
        let deskew = FCoord::new(self.reskew.x, -self.reskew.y);
        (deskew, reskew)
    }

    // ------------------------------------------------------------ columns
    /// `MakeColumns(single_column)`
    fn make_columns(&mut self, single_column: bool) -> bool {
        let mut part_sets: Vec<u32> = Vec::new();
        let cw = self.tf.column_widths.clone();
        let cb = |w: i32| common_width(&cw, w);
        if !single_column {
            if !self
                .part_grid
                .make_col_part_sets(&mut self.ps, &mut self.sets, &mut part_sets)
            {
                return false;
            }
            assert_eq!(self.part_grid.gridheight(), self.gridheight());
            let mut good_only = true;
            loop {
                for i in 0..self.gridheight() as usize {
                    let line_set = part_sets[i];
                    if line_set != NIL && self.sets.legal_column_candidate(&self.ps, line_set) {
                        let cand = self.sets.copy(&mut self.ps, line_set, good_only);
                        if cand != NIL {
                            let mut cs = std::mem::take(&mut self.column_sets);
                            self.sets.add_to_column_sets_if_unique(
                                &mut self.ps,
                                cand,
                                &mut cs,
                                &cb,
                            );
                            self.column_sets = cs;
                        }
                    }
                }
                good_only = !good_only;
                if !(self.column_sets.is_empty() && !good_only) {
                    break;
                }
            }
            let cs = self.column_sets.clone();
            self.improve_column_candidates(&cs, true, &cb);
            self.improve_column_candidates(&part_sets, false, &cb);
        }
        let single = self
            .part_grid
            .make_single_column_set(&mut self.ps, &mut self.sets, &cb);
        if single != NIL {
            let mut cs = std::mem::take(&mut self.column_sets);
            self.sets
                .add_to_column_sets_if_unique(&mut self.ps, single, &mut cs, &cb);
            self.column_sets = cs;
        }
        let has_columns = !self.column_sets.is_empty();
        if has_columns {
            let any_multi_column = self.assign_columns(&part_sets, &cb);
            self.compute_mean_column_gap(any_multi_column);
        }
        for &ls in &part_sets {
            if ls != NIL {
                self.sets.relinquish_parts(&mut self.ps, ls);
                self.sets.v[ls as usize].alive = false;
            }
        }
        has_columns
    }

    /// `ImproveColumnCandidates(src_sets, column_sets)`; `src_is_columns`: src_sets == column_sets
    fn improve_column_candidates(
        &mut self,
        src_sets: &[u32],
        src_is_columns: bool,
        cb: &dyn Fn(i32) -> bool,
    ) {
        let temp_cols = std::mem::take(&mut self.column_sets);
        let src: Vec<u32> = if src_is_columns {
            temp_cols.clone()
        } else {
            src_sets.to_vec()
        };
        let set_size = temp_cols.len();
        let mut good_only = true;
        loop {
            for &column_candidate in temp_cols.iter().take(set_size) {
                assert!(column_candidate != NIL);
                let improved = self.sets.copy(&mut self.ps, column_candidate, good_only);
                if improved != NIL {
                    self.sets
                        .improve_column_candidate(&mut self.ps, improved, cb, &src);
                    let mut cs = std::mem::take(&mut self.column_sets);
                    self.sets
                        .add_to_column_sets_if_unique(&mut self.ps, improved, &mut cs, cb);
                    self.column_sets = cs;
                }
            }
            good_only = !good_only;
            if !(self.column_sets.is_empty() && !good_only) {
                break;
            }
        }
        if self.column_sets.is_empty() {
            self.column_sets = temp_cols;
        } else {
            for s in temp_cols {
                self.sets.delete_set(&mut self.ps, s);
            }
        }
    }

    /// `AssignColumns(part_sets)`
    fn assign_columns(&mut self, part_sets: &[u32], cb: &dyn Fn(i32) -> bool) -> bool {
        let set_count = part_sets.len();
        assert_eq!(set_count as i32, self.gridheight());
        self.best_columns = vec![NIL; set_count];
        let column_count = self.column_sets.len();
        let mut any_columns_possible = vec![false; set_count];
        let mut assigned_costs = vec![i32::MAX; set_count];
        let mut costs = vec![vec![0i32; column_count]; set_count];
        for part_i in 0..set_count {
            let line_set = part_sets[part_i];
            for col_i in 0..column_count {
                if line_set != NIL
                    && self
                        .sets
                        .compatible_columns(&self.ps, self.column_sets[col_i], line_set, cb)
                {
                    costs[part_i][col_i] =
                        self.sets
                            .unmatched_width(&self.ps, self.column_sets[col_i], line_set);
                    any_columns_possible[part_i] = true;
                } else {
                    costs[part_i][col_i] = i32::MAX;
                }
            }
        }
        let mut any_multi_column = false;
        let (mut start, mut end) = (0i32, 0i32);
        while self.biggest_unassigned_range(
            set_count as i32,
            &any_columns_possible,
            &mut start,
            &mut end,
        ) {
            let column_set_id =
                range_modal_column_set(&costs, &assigned_costs, start, end, column_count);
            shrink_range_to_longest_run(
                &costs,
                &assigned_costs,
                &any_columns_possible,
                column_set_id,
                &mut start,
                &mut end,
            );
            extend_range_past_small_gaps(
                &costs,
                &assigned_costs,
                &any_columns_possible,
                column_set_id,
                -1,
                -1,
                &mut start,
            );
            end -= 1;
            extend_range_past_small_gaps(
                &costs,
                &assigned_costs,
                &any_columns_possible,
                column_set_id,
                1,
                set_count as i32,
                &mut end,
            );
            end += 1;
            self.assign_column_to_range(column_set_id, start, end, &costs, &mut assigned_costs);
            if self
                .sets
                .good_column_count(&self.ps, self.column_sets[column_set_id])
                > 1
            {
                any_multi_column = true;
            }
        }
        if self.best_columns[0] == NIL {
            let gh = self.gridheight();
            self.assign_column_to_range(0, 0, gh, &costs, &mut assigned_costs);
        }
        any_multi_column
    }

    /// `BiggestUnassignedRange`
    fn biggest_unassigned_range(
        &self,
        set_count: i32,
        any_columns_possible: &[bool],
        best_start: &mut i32,
        best_end: &mut i32,
    ) -> bool {
        let mut best_range_size = 0;
        *best_start = set_count;
        *best_end = set_count;
        let mut end = set_count;
        let mut start = 0;
        while start < self.gridheight() {
            while start < set_count {
                if self.best_columns[start as usize] == NIL && any_columns_possible[start as usize]
                {
                    break;
                }
                start += 1;
            }
            let mut range_size = 1;
            end = start + 1;
            while end < set_count {
                if self.best_columns[end as usize] != NIL {
                    break;
                }
                if any_columns_possible[end as usize] {
                    range_size += 1;
                }
                end += 1;
            }
            if start < set_count && range_size > best_range_size {
                best_range_size = range_size;
                *best_start = start;
                *best_end = end;
            }
            start = end;
        }
        let _ = end;
        *best_start < *best_end
    }

    /// `AssignColumnToRange`
    fn assign_column_to_range(
        &mut self,
        column_set_id: usize,
        start: i32,
        end: i32,
        costs: &[Vec<i32>],
        assigned_costs: &mut [i32],
    ) {
        let column_set = self.column_sets[column_set_id];
        for i in start..end {
            assigned_costs[i as usize] = costs[i as usize][column_set_id];
            self.best_columns[i as usize] = column_set;
        }
    }

    /// `ComputeMeanColumnGap(any_multi_column)`
    fn compute_mean_column_gap(&mut self, any_multi_column: bool) {
        let (mut total_gap, mut total_width, mut gap_samples, mut width_samples) = (0, 0, 0, 0);
        for i in 0..self.gridheight() as usize {
            let bc = self.best_columns[i];
            assert!(bc != NIL);
            self.sets.accumulate_column_widths_and_gaps(
                &self.ps,
                bc,
                &mut total_width,
                &mut width_samples,
                &mut total_gap,
                &mut gap_samples,
            );
        }
        self.mean_column_gap = if any_multi_column && gap_samples > 0 {
            total_gap / gap_samples
        } else if width_samples > 0 {
            total_width / width_samples
        } else {
            0
        };
    }

    /// `ReleaseBlobsAndCleanupUnused(block)`
    fn release_blobs_and_cleanup_unused(&mut self, h: &mut Heap, tb: u32) {
        let t = &h.to_blocks[tb as usize];
        let lists = [
            t.blobs,
            t.small_blobs,
            t.noise_blobs,
            t.large_blobs,
            self.image_bblobs,
        ];
        for l in lists {
            // ReleaseAllBlobsAndDeleteUnused: empty the list (unowned blobs are deleted)
            h.bbl.clear(l);
        }
    }

    /// `GridSplitPartitions`
    fn grid_split_partitions(&mut self, h: &mut Heap) {
        let mut gs = super::bbgrid::GridSearch::new();
        gs.start_full_search(&self.part_grid.g);
        let mut dont_repeat = NIL;
        loop {
            let part = self.part_grid.next_full(&mut gs, &self.ps);
            if part == NIL {
                break;
            }
            if self.ps[part].blob_type < RegionType::Unknown || part == dont_repeat {
                continue;
            }
            let column_set = self.best_columns[gs.grid_y() as usize];
            let (mut first_col, mut last_col) =
                self.ps
                    .column_range(&self.sets, self.tf.resolution, part, column_set);
            if first_col > 0 {
                first_col -= 1;
            }
            first_col /= 2;
            last_col /= 2;
            if last_col != first_col + 1 {
                continue;
            }
            let y = self.ps[part].mid_y();
            let mut margin_box = self.ps[part].bounding_box;
            let column = self
                .sets
                .get_column_by_index(&self.ps, column_set, first_col);
            if column == NIL {
                continue;
            }
            margin_box.set_left(self.ps[column].right_at_y(y) + 2);
            let column = self
                .sets
                .get_column_by_index(&self.ps, column_set, last_col);
            if column == NIL {
                continue;
            }
            margin_box.set_right(self.ps[column].left_at_y(y) - 2);
            let mut rs = super::bbgrid::GridSearch::new();
            rs.start_rect_search(self.tf.grid(), &margin_box);
            let mut found = NIL;
            loop {
                let bbox = rs.next_rect_search(self.tf.grid(), &|i| h.bb[i as usize].bx);
                if bbox == NIL {
                    break;
                }
                if h.bb[bbox as usize].bx.overlap(&margin_box) {
                    found = bbox;
                    break;
                }
            }
            if found == NIL {
                self.part_grid.gs_remove(&mut gs, &self.ps);
                let x_middle = (margin_box.l + margin_box.r) / 2;
                let split_part = self.ps.split_at(&mut h.bb, part, x_middle);
                if split_part != NIL {
                    self.part_grid.insert(&self.ps, true, true, split_part);
                } else {
                    dont_repeat = part;
                }
                self.part_grid.insert(&self.ps, true, true, part);
                gs.reposition_iterator(&self.part_grid.g);
            }
        }
    }

    /// `GridMergePartitions`
    fn grid_merge_partitions(&mut self, h: &mut Heap) {
        let cw = self.tf.column_widths.clone();
        let cb = |w: i32| common_width(&cw, w);
        let mut gs = super::bbgrid::GridSearch::new();
        gs.start_full_search(&self.part_grid.g);
        loop {
            let part = self.part_grid.next_full(&mut gs, &self.ps);
            if part == NIL {
                break;
            }
            if self.ps[part].is_unmergeable_type() {
                continue;
            }
            let columns = self.best_columns[gs.grid_y() as usize];
            let mut bx = self.ps[part].bounding_box;
            let y = self.ps[part].mid_y();
            let left_column = self.sets.column_containing(&self.ps, columns, bx.l, y);
            let right_column = self.sets.column_containing(&self.ps, columns, bx.r, y);
            if left_column == NIL || right_column != left_column {
                continue;
            }
            bx.set_left(self.ps[left_column].left_at_y(y));
            bx.set_right(self.ps[right_column].right_at_y(y));
            let mut modified_box = false;
            let mut rs = super::bbgrid::GridSearch::new();
            rs.set_unique_mode(true);
            rs.start_rect_search(&self.part_grid.g, &bx);
            loop {
                let neighbour = self.part_grid.next_rect(&mut rs, &self.ps);
                if neighbour == NIL {
                    break;
                }
                if neighbour == part || self.ps[neighbour].is_unmergeable_type() {
                    continue;
                }
                let nb = self.ps[neighbour].bounding_box;
                if nb.r < bx.l || nb.l > bx.r {
                    continue;
                }
                let (pc, nc) = (&self.ps[part], &self.ps[neighbour]);
                if pc.v_significant_core_overlap(nc) && pc.types_match(nc) {
                    let pb = pc.bounding_box;
                    if nb.l > pc.right_margin && pb.r < nc.left_margin {
                        continue;
                    }
                    if nb.r < pc.left_margin && pb.l > nc.right_margin {
                        continue;
                    }
                    let h_gap = pb.l.max(nb.l) - pb.r.min(nb.r);
                    let mcg = self.mean_column_gap;
                    if (h_gap as f64) < mcg as f64 * K_HORIZONTAL_GAP_MERGE_FRACTION
                        || pb.width() < mcg
                        || nb.width() < mcg
                    {
                        self.part_grid.gs_remove(&mut rs, &self.ps);
                        if !modified_box {
                            self.part_grid.gs_remove(&mut gs, &self.ps);
                            rs.reposition_iterator(&self.part_grid.g);
                            modified_box = true;
                        }
                        self.ps.absorb(&mut h.bb, part, neighbour, Some(&cb));
                    }
                }
            }
            if modified_box {
                self.part_grid.insert(&self.ps, true, true, part);
                gs.reposition_iterator(&self.part_grid.g);
            }
        }
    }

    /// `InsertRemainingNoise(block)`
    fn insert_remaining_noise(&mut self, h: &mut Heap, tb: u32) {
        let noise = h.to_blocks[tb as usize].noise_blobs;
        for blob in h.bbl.ids(noise) {
            if h.bb[blob as usize].owner != NIL {
                continue;
            }
            let mut search_box = h.bb[blob as usize].bx;
            search_box.pad(self.gridsize(), self.gridsize());
            let mut rs = super::bbgrid::GridSearch::new();
            rs.set_unique_mode(true);
            rs.start_rect_search(&self.part_grid.g, &search_box);
            let mut best_part = NIL;
            let mut best_distance = 0;
            loop {
                let part = self.part_grid.next_rect(&mut rs, &self.ps);
                if part == NIL {
                    break;
                }
                if self.ps[part].is_unmergeable_type() {
                    continue;
                }
                let distance = self.projection.distance_of_box_from_partition(
                    &h.bb[blob as usize].bx,
                    &self.ps[part],
                    &self.denorm,
                );
                if best_part == NIL || distance < best_distance {
                    best_part = part;
                    best_distance = distance;
                }
            }
            if best_part != NIL
                && (best_distance as f64)
                    < K_MAX_DIST_TO_PART_SIZE_RATIO * self.ps[best_part].median_height as f64
            {
                self.part_grid.remove(&self.ps, best_part);
                self.ps.add_box(&h.bb, best_part, blob);
                self.part_grid.insert(&self.ps, true, true, best_part);
                let (f, t) = (self.ps[best_part].flow, self.ps[best_part].blob_type);
                let b = &mut h.bb[blob as usize];
                b.owner = best_part;
                b.flow = f;
                b.region_type = t;
            } else {
                h.bb[blob as usize].region_type = RegionType::Noise;
            }
        }
        h.to_block_delete_unowned_noise(tb);
    }

    /// `GridRemoveUnderlinePartitions`
    fn grid_remove_underline_partitions(&mut self) {
        for hline in self.tf.tvs.ids(self.horizontal_lines) {
            let tv = &self.tf.tvs.v[hline as usize];
            if tv.intersects_other_lines {
                continue;
            }
            let line_box = box_from_hline(tv);
            let mut search_box = line_box;
            search_box.pad(0, line_box.height());
            let mut s = super::bbgrid::GridSearch::new();
            s.set_unique_mode(true);
            s.start_rect_search(&self.part_grid.g, &search_box);
            let mut touched_table = false;
            let mut touched_text = false;
            let mut line_part = NIL;
            loop {
                let covered = self.part_grid.next_rect(&mut s, &self.ps);
                if covered == NIL {
                    break;
                }
                let c = &self.ps[covered];
                if c.type_ == PolyType::Table {
                    touched_table = true;
                    break;
                } else if c.is_text_type() {
                    let text_bottom = c.median_bottom;
                    if line_box.b <= text_bottom && text_bottom <= search_box.t {
                        touched_text = true;
                    }
                } else if c.blob_type == RegionType::HLine
                    && line_box.contains(&c.bounding_box)
                    && !c.bounding_box.contains(&line_box)
                {
                    line_part = covered;
                }
            }
            if line_part != NIL && !touched_table && touched_text {
                self.part_grid.remove(&self.ps, line_part);
                self.ps.delete_part(line_part);
            }
        }
    }

    /// `GridInsertHLinePartitions`
    fn grid_insert_hline_partitions(&mut self) {
        for hline in self.tf.tvs.ids(self.horizontal_lines) {
            let line_box = box_from_hline(&self.tf.tvs.v[hline as usize]);
            let vs = self.tf.vertical_skew;
            let part = self.ps.make_line_partition(
                RegionType::HLine,
                vs,
                line_box.l,
                line_box.b,
                line_box.r,
                line_box.t,
            );
            self.ps[part].type_ = PolyType::HorzLine;
            if !self.any_image_in(&line_box) {
                self.part_grid.insert(&self.ps, true, true, part);
            } else {
                self.ps.delete_part(part);
            }
        }
    }

    fn any_image_in(&self, bx: &TBox) -> bool {
        let mut s = super::bbgrid::GridSearch::new();
        s.set_unique_mode(true);
        s.start_rect_search(&self.part_grid.g, bx);
        loop {
            let covered = self.part_grid.next_rect(&mut s, &self.ps);
            if covered == NIL {
                return false;
            }
            if self.ps[covered].is_image_type() {
                return true;
            }
        }
    }

    /// `GridInsertVLinePartitions`
    fn grid_insert_vline_partitions(&mut self) {
        for vline in self.tf.tvs.ids(self.tf.dead_vectors) {
            let tv = &self.tf.tvs.v[vline as usize];
            if !tv.is_separator() {
                continue;
            }
            let mut left = tv.startpt.x.min(tv.endpt.x);
            let mut right = tv.startpt.x.max(tv.endpt.x);
            right += tv.mean_width;
            if left == right {
                if left > 0 {
                    left -= 1;
                } else {
                    right += 1;
                }
            }
            let (sy, ey) = (tv.startpt.y, tv.endpt.y);
            let vs = self.tf.vertical_skew;
            let part = self
                .ps
                .make_line_partition(RegionType::VLine, vs, left, sy, right, ey);
            self.ps[part].type_ = PolyType::VertLine;
            let pb = self.ps[part].bounding_box;
            if !self.any_image_in(&pb) {
                self.part_grid.insert(&self.ps, true, true, part);
            } else {
                self.ps.delete_part(part);
            }
        }
    }

    /// `SetPartitionTypes`
    fn set_partition_types(&mut self) {
        let mut gs = super::bbgrid::GridSearch::new();
        gs.start_full_search(&self.part_grid.g);
        loop {
            let part = self.part_grid.next_full(&mut gs, &self.ps);
            if part == NIL {
                break;
            }
            let cs = self.best_columns[gs.grid_y() as usize];
            let res = self.tf.resolution;
            self.ps.set_partition_type(&self.sets, res, part, cs);
        }
    }

    /// `SmoothPartnerRuns`
    fn smooth_partner_runs(&mut self) {
        let mut gs = super::bbgrid::GridSearch::new();
        gs.start_full_search(&self.part_grid.g);
        loop {
            let part = self.part_grid.next_full(&mut gs, &self.ps);
            if part == NIL {
                break;
            }
            let partner = self.ps.singleton_partner(part, true);
            if partner != NIL {
                assert_eq!(
                    self.ps.singleton_partner(partner, false),
                    part,
                    "SmoothPartnerRuns: inconsistent partner"
                );
            } else if self.ps.singleton_partner(part, false) != NIL {
                let column_set = self.best_columns[gs.grid_y() as usize];
                let column_count = self.sets.column_count(&self.ps, column_set);
                self.ps.smooth_partner_run(part, column_count * 2 + 1);
            }
        }
    }

    /// `AddToTempPartList(part, temp_list)`
    fn add_to_temp_part_list(&self, part: u32, temp: &mut Vec<u32>) {
        let mid_y = self.ps[part].mid_y();
        let lower = self.ps.singleton_partner(part, false);
        let mut pos = temp.len();
        for (i, &test_part) in temp.iter().enumerate() {
            if self.ps[part].type_ == PolyType::Noise || self.ps[test_part].type_ == PolyType::Noise
            {
                continue;
            }
            if test_part == lower {
                pos = i;
                break;
            }
            let nb = self.ps[test_part].median_bottom;
            let nt = self.ps[test_part].median_top;
            let neighbour_y = (nb + nt) / 2;
            if neighbour_y < mid_y {
                pos = i;
                break;
            }
            if !self.ps[part].h_overlaps(&self.ps[test_part])
                && !self.ps[part].within_same_margins(&self.ps[test_part])
            {
                continue;
            }
        }
        temp.insert(pos, part);
    }

    /// `EmptyTempPartList(temp_list, work_set)`
    fn empty_temp_part_list(&mut self, h: &mut Heap, temp: &mut Vec<u32>, work_set: ListId) {
        let (bl, tr, res, gp) = (
            self.bleft(),
            self.tright(),
            self.tf.resolution,
            self.good_parts,
        );
        for part in temp.drain(..) {
            self.ps
                .add_to_working_set(&mut self.ws, h, part, bl, tr, res, gp, work_set);
        }
    }

    /// `TransformToBlocks(blocks, to_blocks)`
    fn transform_to_blocks(&mut self, h: &mut Heap, blocks: ListId, to_blocks: ListId) {
        let work_set = self.ws.l.new_list();
        let mut column_set = NIL;
        let mut temp: Vec<u32> = Vec::new();
        let mut gs = super::bbgrid::GridSearch::new();
        gs.start_full_search(&self.part_grid.g);
        let mut prev_grid_y = -1;
        loop {
            let part = self.part_grid.next_full(&mut gs, &self.ps);
            if part == NIL {
                break;
            }
            let grid_y = gs.grid_y();
            if grid_y != prev_grid_y {
                self.empty_temp_part_list(h, &mut temp, work_set);
                prev_grid_y = grid_y;
            }
            if self.best_columns[grid_y as usize] != column_set {
                column_set = self.best_columns[grid_y as usize];
                assert!(column_set != NIL);
                let (bl, tr, res, gp) = (
                    self.bleft(),
                    self.tright(),
                    self.tf.resolution,
                    self.good_parts,
                );
                self.sets.change_work_columns(
                    &mut self.ps,
                    &mut self.ws,
                    h,
                    column_set,
                    bl,
                    tr,
                    res,
                    gp,
                    work_set,
                );
            }
            if self.ps[part].type_ == PolyType::Noise {
                self.ps.l.push_back(self.noise_parts, part);
            } else {
                self.add_to_temp_part_list(part, &mut temp);
            }
        }
        self.empty_temp_part_list(h, &mut temp, work_set);
        let mut work_it = EIt::new(&self.ws.l, work_set);
        let (bl, tr, res, gp) = (
            self.bleft(),
            self.tright(),
            self.tf.resolution,
            self.good_parts,
        );
        while !work_it.empty(&self.ws.l) {
            let w = work_it.extract(&mut self.ws.l);
            self.ws.extract_completed_blocks(
                &mut self.ps,
                h,
                w,
                bl,
                tr,
                res,
                gp,
                blocks,
                to_blocks,
            );
            work_it.forward(&self.ws.l);
        }
    }

    /// `ReflectForRtl(input_block, bblobs)`
    fn reflect_for_rtl(&mut self, h: &mut Heap, tb: u32) {
        let t = &h.to_blocks[tb as usize];
        let lists = [
            self.image_bblobs,
            t.blobs,
            t.small_blobs,
            t.noise_blobs,
            t.large_blobs,
        ];
        for l in lists {
            for b in h.bbl.ids(l) {
                h.reflect_box_in_y_axis(b);
            }
        }
        self.denorm.push(None, -1.0, 1.0);
    }

    /// `RotateAndReskewBlocks(input_is_rtl, blocks)`
    fn rotate_and_reskew_blocks(&mut self, h: &mut Heap, input_is_rtl: bool, to_blocks: ListId) {
        if input_is_rtl {
            std::mem::swap(&mut self.deskew, &mut self.reskew);
        }
        let mut block_index = 1;
        for tb in h.tbl.ids(to_blocks) {
            let block = h.to_blocks[tb as usize].block;
            if input_is_rtl {
                block_reflect_polygon_in_y_axis(h, block);
            }
            block_rotate(h, block, self.reskew);
            {
                let b = &mut h.ocr.blocks[block as usize];
                b.right_to_left = input_is_rtl;
                b.skew = self.reskew;
                b.index = block_index;
            }
            block_index += 1;
            let blob_rotation = self.compute_block_and_classify_rotation(h, block);
            let bbx = h.ocr.blocks[block as usize].bx;
            let mut widths = Stats::new(0, bbx.width() - 1);
            let mut heights = Stats::new(0, bbx.height() - 1);
            let blobs = h.to_blocks[tb as usize].blobs;
            rotate_and_explode_blob_list(h, blob_rotation, blobs, &mut widths, &mut heights);
            let rows = h.to_blocks[tb as usize].rows;
            for r in h.rowl.ids(rows) {
                let bl = h.rows[r as usize].blobs;
                rotate_and_explode_blob_list(h, blob_rotation, bl, &mut widths, &mut heights);
            }
            h.ocr.blocks[block as usize].median_size = (
                (widths.median() + 0.5) as i32,
                (heights.median() + 0.5) as i32,
            );
        }
    }

    /// `ComputeBlockAndClassifyRotation(block)` -> blob_rotation
    fn compute_block_and_classify_rotation(&self, h: &mut Heap, block: u32) -> FCoord {
        let mut classify_rotation = self.text_rotation;
        let mut block_rotation = FCoord::new(1.0, 0.0);
        let is_vert = h.ocr.blocks[block as usize]
            .poly
            .as_ref()
            .is_some_and(|p| p.kind == PolyType::VerticalText);
        if is_vert {
            block_rotation = if self.rerotate.x == 0.0 {
                self.rerotate
            } else {
                FCoord::new(0.0, -1.0)
            };
            block_rotate(h, block, block_rotation);
            classify_rotation = FCoord::new(1.0, 0.0);
        }
        block_rotation.rotate(self.rotation);
        let blob_rotation = block_rotation;
        block_rotation.y = -block_rotation.y;
        let b = &mut h.ocr.blocks[block as usize];
        b.re_rotation = block_rotation;
        b.classify_rotation = classify_rotation;
        blob_rotation
    }
}

/// `BoxFromHLine(hline)`
fn box_from_hline(hline: &super::tabvector::TabVector) -> TBox {
    let mut top = hline.startpt.y.max(hline.endpt.y);
    let mut bottom = hline.startpt.y.min(hline.endpt.y);
    top += hline.mean_width;
    if top == bottom {
        if bottom > 0 {
            bottom -= 1;
        } else {
            top += 1;
        }
    }
    TBox::from_pts(
        ICoord::new(hline.startpt.x, bottom),
        ICoord::new(hline.endpt.x, top),
    )
}

/// `RangeModalColumnSet`
fn range_modal_column_set(
    costs: &[Vec<i32>],
    assigned_costs: &[i32],
    start: i32,
    end: i32,
    column_count: usize,
) -> usize {
    let mut column_stats = Stats::new(0, column_count as i32 - 1);
    for part_i in start..end {
        for col_j in 0..column_count {
            if costs[part_i as usize][col_j] < assigned_costs[part_i as usize] {
                column_stats.add(col_j as i32, 1);
            }
        }
    }
    assert!(column_stats.get_total() > 0);
    column_stats.mode() as usize
}

/// `ShrinkRangeToLongestRun`
fn shrink_range_to_longest_run(
    costs: &[Vec<i32>],
    assigned_costs: &[i32],
    any_columns_possible: &[bool],
    column_set_id: usize,
    best_start: &mut i32,
    best_end: &mut i32,
) {
    let orig_start = *best_start;
    let orig_end = *best_end;
    let mut best_range_size = 0;
    *best_start = orig_end;
    *best_end = orig_end;
    let mut end;
    let mut start = orig_start;
    while start < orig_end {
        while start < orig_end {
            if costs[start as usize][column_set_id] < assigned_costs[start as usize]
                || !any_columns_possible[start as usize]
            {
                break;
            }
            start += 1;
        }
        end = start + 1;
        while end < orig_end {
            if costs[end as usize][column_set_id] >= assigned_costs[start as usize]
                && any_columns_possible[end as usize]
            {
                break;
            }
            end += 1;
        }
        if start < orig_end && end - start > best_range_size {
            best_range_size = end - start;
            *best_start = start;
            *best_end = end;
        }
        start = end;
    }
}

/// `ExtendRangePastSmallGaps`
fn extend_range_past_small_gaps(
    costs: &[Vec<i32>],
    assigned_costs: &[i32],
    any_columns_possible: &[bool],
    column_set_id: usize,
    step: i32,
    end: i32,
    start: &mut i32,
) {
    if *start == end {
        return;
    }
    loop {
        let mut barrier_size = 0;
        let mut i = *start + step;
        while i != end {
            if costs[i as usize][column_set_id] < assigned_costs[i as usize] {
                break;
            }
            if any_columns_possible[i as usize] {
                barrier_size += 1;
            }
            i += step;
        }
        if barrier_size > K_MAX_INCOMPATIBLE_COLUMN_COUNT {
            return;
        }
        if i == end {
            *start = i - step;
            return;
        }
        let mut good_size = 1;
        i += step;
        while i != end {
            if costs[i as usize][column_set_id] < assigned_costs[i as usize] {
                good_size += 1;
            } else if any_columns_possible[i as usize] {
                break;
            }
            i += step;
        }
        if good_size >= barrier_size {
            *start = i - step;
        }
        if good_size < barrier_size {
            break;
        }
    }
}

/// `BLOCK::rotate(rotation)`: the polygon is rotated and the box becomes the polygon's box
pub fn block_rotate(h: &mut Heap, block: u32, rotation: FCoord) {
    let b = &mut h.ocr.blocks[block as usize];
    if let Some(p) = b.poly.as_mut() {
        for pt in p.pts.iter_mut() {
            let mut pos = FCoord::new(pt.x as f32, pt.y as f32);
            pos.rotate(rotation);
            pt.x = ((pos.x + 0.5).floor()) as i16 as i32;
            pt.y = ((pos.y + 0.5).floor()) as i16 as i32;
        }
        *p = super::colpartset::poly_block_from_points(std::mem::take(&mut p.pts), p.kind);
        b.bx = p.bx;
    }
}

/// `BLOCK::reflect_polygon_in_y_axis`
pub fn block_reflect_polygon_in_y_axis(h: &mut Heap, block: u32) {
    let b = &mut h.ocr.blocks[block as usize];
    if let Some(p) = b.poly.as_mut() {
        for pt in p.pts.iter_mut() {
            pt.x = (-pt.x) as i16 as i32;
        }
        *p = super::colpartset::poly_block_from_points(std::mem::take(&mut p.pts), p.kind);
        b.bx = p.bx;
    }
}

/// `RotateAndExplodeBlobList(blob_rotation, bblobs, widths, heights)`
fn rotate_and_explode_blob_list(
    h: &mut Heap,
    blob_rotation: FCoord,
    bblobs: ListId,
    widths: &mut Stats,
    heights: &mut Stats,
) {
    let mut it = EIt::new(&h.bbl, bblobs);
    it.mark_cycle_pt();
    while !it.cycled_list(&h.bbl) {
        let blob = it.data();
        let cb = h.bb[blob as usize].cblob;
        let outlines = h.cblobs[cb as usize].outlines;
        if !h.ols.links.singleton(outlines) {
            let mut ol_it = EIt::new(&h.ols.links, outlines);
            while !ol_it.empty(&h.ols.links) {
                let o = ol_it.extract(&mut h.ols.links);
                let nb = h.ols.blob_from_outline(o);
                let c = h.add_cblob(nb);
                let new_blob = h.new_bbox(c);
                it.add_after_stay_put(&mut h.bbl, new_blob);
                ol_it.forward(&h.ols.links);
            }
            it.extract(&mut h.bbl);
        } else {
            if blob_rotation.x != 1.0 || blob_rotation.y != 0.0 {
                h.ols.rotate_outline_list(outlines, blob_rotation);
            }
            h.compute_bounding_box(blob);
            widths.add(h.bb[blob as usize].bx.width(), 1);
            heights.add(h.bb[blob as usize].bx.height(), 1);
        }
        it.forward(&h.bbl);
    }
}

/// Result of `AutoPageSeg`
pub struct AutoSegOut {
    /// BLOCK_LIST (Heap::ocr.blockl)
    pub blocks: ListId,
    /// TO_BLOCK_LIST (Heap::tbl)
    pub to_blocks: ListId,
    pub deskew: FCoord,
    pub reskew: FCoord,
    /// estimated resolution
    pub resolution: i32,
    /// diacritic_blobs (BLOBNBOX_LIST): the diacritic/noise blobs separated out by StrokeWidth
    pub diacritic_blobs: ListId,
}

/// `Tesseract::AutoPageSeg` (+ `SetupPageSegAndDetectOrientation`): column/block finding on the binary image `bin` (lines are
/// removed). `rtl`: the main language is right-to-left (`right_to_left()`).
/// Returns the Heap and the block lists; if the blocks are empty the page is empty.
pub fn auto_page_seg(
    bin: &mut Bitmap,
    source_resolution: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
) -> (Heap, AutoSegOut) {
    auto_page_seg_in(bin, false, source_resolution, pageseg_mode, rtl, lp)
}

/// [`auto_page_seg`]; `release`: the caller does not need `bin` afterwards, its memory is freed (`bin` becomes
/// empty) as soon as the components have been found (the rest of the analysis works on the blobs and the
/// packed masks).
pub(crate) fn auto_page_seg_in(
    bin: &mut Bitmap,
    release: bool,
    source_resolution: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
) -> (Heap, AutoSegOut) {
    let osd: Option<&crate::osd::OsdCtx> = lp.osd.as_deref();
    // LineFinder::FindAndRemoveLines + ImageFind::FindImages
    let mut prep =
        super::linefind::prepare_lines(bin, source_resolution, psm::col_find_enabled(pageseg_mode));
    let bits = prep.bits.take().expect("prepare_lines packs the image");
    // ImageFind::FindImages and textord_.find_components(pix_binary_, ...) only read the line-free image ->
    // independent of each other, parallel (same result)
    let binr: &Bitmap = bin;
    let (photo_mask, (mut h, block, tb)) = super::par::join(
        || {
            let r = super::imagefind::find_images_packed(&bits);
            drop(bits);
            r
        },
        || {
            let r = super::tordmain::find_components_lp(binr, true, lp);
            r
        },
    );
    let mut photo_mask = photo_mask;
    if release {
        *bin = Bitmap::default();
    }
    h.ocr.blocks[block as usize].right_to_left = rtl;
    let blocks = h.ocr.blockl.new_list();
    let to_blocks = h.tbl.new_list();
    let diacritic_blobs = h.bbl.new_list();
    let mut out = AutoSegOut {
        blocks,
        to_blocks,
        deskew: FCoord::new(1.0, 0.0),
        reskew: FCoord::new(1.0, 0.0),
        resolution: source_resolution,
        diacritic_blobs,
    };
    let blkbox = h.ocr.blocks[block as usize].bx;
    let mut estimated_resolution = source_resolution;
    let line_size = h.to_blocks[tb as usize].line_size;
    if source_resolution == K_MIN_CREDIBLE_RESOLUTION {
        let res = super::geom::int_cast_rounded(line_size as f64 * K_RESOLUTION_ESTIMATION_FACTOR);
        if res > estimated_resolution && res < K_MAX_CREDIBLE_RESOLUTION {
            estimated_resolution = res;
            // sequential part: messages are collected in Tesseract order (must not be moved to the parallel part)
            lp.tprintf(format!("Estimating resolution as {estimated_resolution}"));
        }
    }
    out.resolution = estimated_resolution;
    if line_size < 2.0 {
        return (h, out);
    }
    let mut tvs = prep.tvs;
    tvs.vertical_gap_fraction = lp.textord_tabvector_vertical_gap_fraction;
    tvs.vertical_box_ratio = lp.textord_tabvector_vertical_box_ratio;
    let mut finder = ColumnFinder::new(
        &mut h,
        line_size as i32,
        blkbox.botleft(),
        blkbox.topright(),
        estimated_resolution,
        lp.textord_use_cjk_fp_model,
        lp.textord_tabfind_aligned_gap_fraction,
        tvs,
        prep.v_lines,
        prep.h_lines,
        prep.vertical_x,
        prep.vertical_y,
    );
    finder.messages = lp.messages.clone();
    finder.setup_and_filter_noise(&mut h, pageseg_mode, &mut photo_mask, tb);
    // textord_tabfind_force_vertical_text = false; textord_tabfind_vertical_text = true
    let mut vertical_text = pageseg_mode == psm::SINGLE_BLOCK_VERT_TEXT;
    let mut osd_blobs = Vec::new();
    if !vertical_text && psm::orientation_enabled(pageseg_mode) {
        vertical_text = finder
            .stroke_width
            .as_mut()
            .unwrap()
            .test_vertical_text_direction(
                &mut h,
                lp.textord_tabfind_vertical_text_ratio,
                tb,
                &mut osd_blobs,
            );
    }
    // OSD (PSM 1/12; if osd_tess and osr exist): os_detect_blobs + orientation decision
    let mut osd_orientation = 0;
    if let Some(ctx) = osd.filter(|_| psm::osd_enabled(pageseg_mode)) {
        let cbs: Vec<_> = osd_blobs
            .iter()
            .map(|&b| h.cblobs[h.bb[b as usize].cblob as usize])
            .collect();
        match ctx.detect_for_layout(
            &h.ols,
            &cbs,
            vertical_text,
            pageseg_mode == psm::OSD_ONLY,
            lp.messages.as_ref(),
        ) {
            Ok(d) => {
                finder.cjk_script |= d.cjk;
                osd_orientation = d.osd_orientation;
            }
            // Tesseract: std::out_of_range (only for featureless blobs); orientation does not change
            Err(e) => eprintln!("{}", e),
        }
        // PSM 0: no blocks are found after os_detect_blobs (SetupPageSegAndDetectOrientation returns nullptr)
        if pageseg_mode == psm::OSD_ONLY {
            return (h, out);
        }
    }
    finder.correct_orientation(&mut h, tb, vertical_text, osd_orientation);
    let result = finder.find_blocks(
        &mut h,
        pageseg_mode,
        tb,
        &mut photo_mask,
        blocks,
        Some(diacritic_blobs),
        to_blocks,
    );
    super::colpartgrid::PixIntegral::release_buffers();
    if result >= 0 {
        let (d, r) = finder.get_deskew_vectors();
        out.deskew = d;
        out.reskew = r;
    }
    (h, out)
}

#[allow(unused)]
fn _unused(_: &ColPartition, _: &BlobNBox, _: FlowType) {}
