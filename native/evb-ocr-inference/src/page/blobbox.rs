// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/blobbox.cpp, src/ccstruct/blobbox.h
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! blobbox.h/.cpp port: BLOBNBOX, TO_ROW, TO_BLOCK and the "heap" (`Heap`) holding their lists.
//!
//! In Tesseract the objects live in embedded lists traversed via pointers; here every type is kept in an arena
//! and the lists are built with `elist::Links` (identical iterator semantics). `Heap` carries the whole
//! textord state of a single page.
#![allow(dead_code)]

use super::elist::{EIt, Links, ListId, NIL};
use super::geom::{FCoord, ICoord, QSpline, Stats, TBox};
use super::outline::{CBlob, Outlines, STEP_COORDS};

pub const K_DESCENDER_FRACTION: f64 = 0.25;
pub const K_XHEIGHT_FRACTION: f64 = 0.5;
pub const K_ASCENDER_FRACTION: f64 = 0.25;
pub const K_XHEIGHT_CAP_RATIO: f64 =
    K_XHEIGHT_FRACTION / (K_XHEIGHT_FRACTION + K_ASCENDER_FRACTION);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PitchType {
    #[default]
    Dunno,
    DefFixed,
    MaybeFixed,
    DefProp,
    MaybeProp,
    CorrFixed,
    CorrProp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum TabType {
    #[default]
    None,
    Deleted,
    MaybeRagged,
    MaybeAligned,
    Confirmed,
    VLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum RegionType {
    Noise,
    HLine,
    VLine,
    RectImage,
    PolyImage,
    #[default]
    Unknown,
    VertText,
    Text,
}
impl RegionType {
    pub fn is_text(self) -> bool {
        matches!(self, RegionType::Text | RegionType::VertText)
    }
    pub fn is_image(self) -> bool {
        matches!(self, RegionType::RectImage | RegionType::PolyImage)
    }
    pub fn is_line(self) -> bool {
        matches!(self, RegionType::HLine | RegionType::VLine)
    }
    pub fn unmergeable(self) -> bool {
        self.is_line() || self.is_image()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum FlowType {
    #[default]
    None,
    NonText,
    Neighbours,
    Chain,
    StrongChain,
    TextOnImage,
    Leader,
}
/// `DominatesInMerge`
pub fn dominates_in_merge(t1: FlowType, t2: FlowType) -> bool {
    if t1 == FlowType::Leader {
        return false;
    }
    if t2 == FlowType::Leader {
        return true;
    }
    t1 >= t2
}

/// BlobNeighbourDir: 0 left, 1 bottom, 2 right, 3 top
pub const BND_LEFT: usize = 0;
pub const BND_BELOW: usize = 1;
pub const BND_RIGHT: usize = 2;
pub const BND_ABOVE: usize = 3;

/// BlobSpecialTextType
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpecialText {
    None,
    Italic,
    Digit,
    Math,
    Unclear,
    #[default]
    Skip,
}

/// BLOBNBOX
#[derive(Clone, Debug)]
pub struct BlobNBox {
    /// C_BLOB id (`Heap::cblobs`), NIL if absent
    pub cblob: u32,
    pub bx: TBox,
    pub red_box: TBox,
    pub area: i32,
    pub repeated_set: i32,
    pub left_tab_type: TabType,
    pub right_tab_type: TabType,
    pub region_type: RegionType,
    pub flow: FlowType,
    pub spt_type: SpecialText,
    pub joined: bool,
    pub reduced: bool,
    pub left_rule: i32,
    pub right_rule: i32,
    pub left_crossing_rule: i32,
    pub right_crossing_rule: i32,
    pub base_char_top: i32,
    pub base_char_bottom: i32,
    pub baseline_y: i32,
    pub line_crossings: i32,
    pub base_char_blob: u32,
    /// ColPartition owner (NIL = none)
    pub owner: u32,
    pub neighbours: [u32; 4],
    pub good_stroke_neighbours: [bool; 4],
    pub horz_stroke_width: f32,
    pub vert_stroke_width: f32,
    pub area_stroke_width: f32,
    pub horz_possible: bool,
    pub vert_possible: bool,
    pub leader_on_left: bool,
    pub leader_on_right: bool,
    pub owns_cblob: bool,
}

impl BlobNBox {
    fn empty() -> BlobNBox {
        BlobNBox {
            cblob: NIL,
            bx: TBox::NULL,
            red_box: TBox::NULL,
            area: 0,
            repeated_set: 0,
            left_tab_type: TabType::None,
            right_tab_type: TabType::None,
            region_type: RegionType::Unknown,
            flow: FlowType::None,
            spt_type: SpecialText::Skip,
            joined: false,
            reduced: false,
            left_rule: 0,
            right_rule: 0,
            left_crossing_rule: 0,
            right_crossing_rule: 0,
            base_char_top: 0,
            base_char_bottom: 0,
            baseline_y: 0,
            line_crossings: 0,
            base_char_blob: NIL,
            owner: NIL,
            neighbours: [NIL; 4],
            good_stroke_neighbours: [false; 4],
            horz_stroke_width: 0.0,
            vert_stroke_width: 0.0,
            area_stroke_width: 0.0,
            horz_possible: false,
            vert_possible: false,
            leader_on_left: false,
            leader_on_right: false,
            owns_cblob: false,
        }
    }
    pub fn is_diacritic(&self) -> bool {
        self.base_char_top != self.bx.t || self.base_char_bottom != self.bx.b
    }
    pub fn set_diacritic_box(&mut self, b: TBox) {
        self.base_char_top = b.t;
        self.base_char_bottom = b.b;
    }
    pub fn set_bounding_box(&mut self, b: TBox) {
        self.bx = b;
        self.base_char_top = b.t;
        self.base_char_bottom = b.b;
    }
    pub fn deletable_noise(&self) -> bool {
        self.owner == NIL && self.region_type == RegionType::Noise
    }
    pub fn uniquely_vertical(&self) -> bool {
        self.vert_possible && !self.horz_possible
    }
    pub fn uniquely_horizontal(&self) -> bool {
        self.horz_possible && !self.vert_possible
    }
    pub fn clear_neighbours(&mut self) {
        self.neighbours = [NIL; 4];
        self.good_stroke_neighbours = [false; 4];
    }
    pub fn set_neighbour(&mut self, n: usize, nb: u32, good: bool) {
        self.neighbours[n] = nb;
        self.good_stroke_neighbours[n] = good;
    }
}

/// TO_ROW
#[derive(Clone, Debug)]
pub struct ToRow {
    pub blobs: ListId,
    pub y_min: f32,
    pub y_max: f32,
    pub initial_y_min: f32,
    pub m: f32,
    pub c: f32,
    pub error: f32,
    pub para_c: f32,
    pub para_error: f32,
    pub y_origin: f32,
    pub credibility: f32,
    pub num_repeated_sets: i32,
    pub merged: bool,
    pub all_caps: bool,
    pub used_dm_model: bool,
    pub projection_left: i32,
    pub projection_right: i32,
    pub pitch_decision: PitchType,
    pub fixed_pitch: f32,
    pub fp_space: f32,
    pub fp_nonsp: f32,
    pub pr_space: f32,
    pub pr_nonsp: f32,
    pub spacing: f32,
    pub xheight: f32,
    pub xheight_evidence: i32,
    pub ascrise: f32,
    pub descdrop: f32,
    pub body_size: f32,
    pub min_space: i32,
    pub max_nonspace: i32,
    pub space_threshold: i32,
    pub kern_size: f32,
    pub space_size: f32,
    /// repeated-character words (WERD ids)
    pub rep_words: Vec<u32>,
    /// fixed range cells (ICOORDELT_LIST)
    pub char_cells: Vec<ICoord>,
    pub baseline: QSpline,
    pub projection: Stats,
}

impl ToRow {
    pub const K_ERROR_WEIGHT: f32 = 3.0;
    fn cleared(blobs: ListId) -> ToRow {
        ToRow {
            blobs,
            y_min: 0.0,
            y_max: 0.0,
            initial_y_min: 0.0,
            m: 0.0,
            c: 0.0,
            error: 0.0,
            para_c: 0.0,
            para_error: 0.0,
            y_origin: 0.0,
            credibility: 0.0,
            num_repeated_sets: -1,
            merged: false,
            all_caps: false,
            used_dm_model: false,
            projection_left: 0,
            projection_right: 0,
            pitch_decision: PitchType::Dunno,
            fixed_pitch: 0.0,
            fp_space: 0.0,
            fp_nonsp: 0.0,
            pr_space: 0.0,
            pr_nonsp: 0.0,
            spacing: 0.0,
            xheight: 0.0,
            xheight_evidence: 0,
            ascrise: 0.0,
            descdrop: 0.0,
            body_size: 0.0,
            min_space: 0,
            max_nonspace: 0,
            space_threshold: 0,
            kern_size: 0.0,
            space_size: 0.0,
            rep_words: Vec::new(),
            char_cells: Vec::new(),
            baseline: QSpline::default(),
            projection: Stats::new(0, 1),
        }
    }
    pub fn mean_y(&self) -> f32 {
        (self.y_min + self.y_max) / 2.0
    }
    pub fn intercept(&self) -> f32 {
        self.y_origin
    }
    pub fn set_line(&mut self, m: f32, c: f32, e: f32) {
        self.m = m;
        self.c = c;
        self.error = e;
    }
    pub fn set_limits(&mut self, lo: f32, hi: f32) {
        self.y_min = lo;
        self.y_max = hi;
    }
    pub fn rep_chars_marked(&self) -> bool {
        self.num_repeated_sets != -1
    }
}

/// TO_BLOCK
#[derive(Clone, Debug)]
pub struct ToBlock {
    /// associated BLOCK (Heap::blocks)
    pub block: u32,
    pub blobs: ListId,
    pub underlines: ListId,
    pub noise_blobs: ListId,
    pub small_blobs: ListId,
    pub large_blobs: ListId,
    pub rows: ListId,
    pub pitch_decision: PitchType,
    pub line_spacing: f32,
    pub line_size: f32,
    pub max_blob_size: f32,
    pub baseline_offset: f32,
    pub xheight: f32,
    pub fixed_pitch: f32,
    pub kern_size: f32,
    pub space_size: f32,
    pub min_space: i32,
    pub max_nonspace: i32,
    pub fp_space: f32,
    pub fp_nonsp: f32,
    pub pr_space: f32,
    pub pr_nonsp: f32,
    pub key_row: u32,
}

/// The entire page textord state.
#[derive(Clone, Debug, Default)]
pub struct Heap {
    pub ols: Outlines,
    /// C_BLOB arena and lists
    pub cblobs: Vec<CBlob>,
    pub cbl: Links,
    /// BLOBNBOX arena and lists
    pub bb: Vec<BlobNBox>,
    pub bbl: Links,
    /// TO_ROW arena and lists (ELIST2)
    pub rows: Vec<ToRow>,
    pub rowl: Links,
    pub to_blocks: Vec<ToBlock>,
    /// TO_BLOCK_LIST links (element = to_blocks index)
    pub tbl: Links,
    /// the page's top-right corner (page_tr_)
    pub page_tr: ICoord,
    /// BLOCK / ROW / WERD
    pub ocr: super::ocr::OcrStore,
    /// page layout parameters coming from the language configuration (reads tospace etc.)
    pub lp: super::lparams::LayoutParams,
}

impl Heap {
    pub fn new(ols: Outlines, w: i32, h: i32) -> Heap {
        Heap {
            ols,
            cblobs: Vec::new(),
            cbl: Links::new(false),
            bb: Vec::new(),
            bbl: Links::new(false),
            rows: Vec::new(),
            rowl: Links::new(true),
            to_blocks: Vec::new(),
            tbl: Links::new(false),
            page_tr: ICoord::new(w, h),
            ocr: super::ocr::OcrStore::new(),
            lp: super::lparams::LayoutParams::default(),
        }
    }

    // ------------------------------------------------ C_BLOB
    pub fn add_cblob(&mut self, cb: CBlob) -> u32 {
        self.cblobs.push(cb);
        self.cbl.add_elem()
    }
    pub fn cblob_box(&self, c: u32) -> TBox {
        self.ols.blob_box(&self.cblobs[c as usize])
    }
    pub fn cblob_area(&self, c: u32) -> i32 {
        self.ols.blob_area(&self.cblobs[c as usize])
    }
    pub fn cblob_perimeter(&self, c: u32) -> i32 {
        self.ols.blob_perimeter(&self.cblobs[c as usize])
    }
    pub fn cblob_outlines(&self, c: u32) -> Vec<u32> {
        self.ols.links.ids(self.cblobs[c as usize].outlines)
    }

    // ------------------------------------------------ BLOBNBOX
    /// `new BLOBNBOX(C_BLOB*)`
    pub fn new_bbox(&mut self, cblob: u32) -> u32 {
        let mut b = BlobNBox::empty();
        if cblob != NIL {
            b.bx = self.cblob_box(cblob);
            b.cblob = cblob;
            b.area = self.cblob_area(cblob);
        }
        let id = self.bb.len() as u32;
        self.bb.push(b);
        self.bbl.add_elem();
        self.reinit(id);
        id
    }
    /// `BLOBNBOX::ReInit`
    pub fn reinit(&mut self, id: u32) {
        let cb = self.bb[id as usize].cblob;
        let perim = if cb != NIL {
            self.cblob_perimeter(cb)
        } else {
            0
        };
        let b = &mut self.bb[id as usize];
        b.joined = false;
        b.reduced = false;
        b.repeated_set = 0;
        b.left_tab_type = TabType::None;
        b.right_tab_type = TabType::None;
        b.region_type = RegionType::Unknown;
        b.flow = FlowType::None;
        b.spt_type = SpecialText::Skip;
        b.left_rule = 0;
        b.right_rule = 0;
        b.left_crossing_rule = 0;
        b.right_crossing_rule = 0;
        if b.area_stroke_width == 0.0 && b.area > 0 && cb != NIL && perim != 0 {
            b.area_stroke_width = 2.0 * b.area as f32 / perim as f32;
        }
        b.owner = NIL;
        b.base_char_top = b.bx.t;
        b.base_char_bottom = b.bx.b;
        b.baseline_y = b.bx.b;
        b.line_crossings = 0;
        b.base_char_blob = NIL;
        b.horz_possible = false;
        b.vert_possible = false;
        b.leader_on_left = false;
        b.leader_on_right = false;
        b.clear_neighbours();
    }
    #[inline]
    pub fn bbox(&self, id: u32) -> TBox {
        self.bb[id as usize].bx
    }
    pub fn new_bbox_list(&mut self) -> ListId {
        self.bbl.new_list()
    }

    /// `BLOBNBOX::compute_bounding_box`
    pub fn compute_bounding_box(&mut self, id: u32) {
        let c = self.bb[id as usize].cblob;
        let bx = self.cblob_box(c);
        let b = &mut self.bb[id as usize];
        b.bx = bx;
        b.base_char_top = bx.t;
        b.base_char_bottom = bx.b;
        b.baseline_y = bx.b;
    }
    /// `BLOBNBOX::merge`
    pub fn merge(&mut self, id: u32, next: u32) {
        let nb = self.bb[next as usize].bx;
        let b = &mut self.bb[id as usize];
        b.bx.add(&nb);
        let bx = b.bx;
        b.set_diacritic_box(bx);
        self.bb[next as usize].joined = true;
    }
    /// `BLOBNBOX::really_merge`
    pub fn really_merge(&mut self, id: u32, other: u32) {
        let oc = self.bb[other as usize].cblob;
        if oc != NIL {
            let dst = self.cblobs[self.bb[id as usize].cblob as usize].outlines;
            let src = self.cblobs[oc as usize].outlines;
            let mut it = EIt::new(&self.ols.links, dst);
            it.add_list_after(&mut self.ols.links, src);
        }
        self.compute_bounding_box(id);
    }
    /// `BLOBNBOX::EstimateBaselinePosition`
    pub fn estimate_baseline_position(&mut self, id: u32) {
        let y = self.estimated_baseline_position(id);
        self.bb[id as usize].baseline_y = y;
    }
    /// The value `BLOBNBOX::EstimateBaselinePosition` stores.
    pub fn estimated_baseline_position(&self, id: u32) -> i32 {
        let b = &self.bb[id as usize];
        if b.cblob != NIL {
            self.ols
                .estimate_baseline_position(&self.cblobs[b.cblob as usize])
        } else {
            b.bx.b
        }
    }

    /// `find_cblob_limits` (with rotation)
    pub fn find_cblob_limits(
        &self,
        c: u32,
        leftx: f32,
        rightx: f32,
        rotation: FCoord,
    ) -> (f32, f32) {
        let (mut ymin, mut ymax) = (i32::MAX as f32, -(i32::MAX as f32));
        for o in self.cblob_outlines(c) {
            let ol = self.ols.get(o);
            let mut pos = ol.start;
            pos.rotate(rotation);
            for &s in &ol.steps {
                if pos.x as f32 >= leftx && pos.x as f32 <= rightx {
                    let y = pos.y as f32;
                    if y < ymin {
                        ymin = y;
                    }
                    if y > ymax {
                        ymax = y;
                    }
                }
                let mut v = STEP_COORDS[s as usize];
                v.rotate(rotation);
                pos += v;
            }
        }
        (ymin, ymax)
    }
    /// `find_cblob_vlimits`
    pub fn find_cblob_vlimits(&self, c: u32, leftx: f32, rightx: f32) -> (f32, f32) {
        let (mut ymin, mut ymax) = (i32::MAX as f32, -(i32::MAX as f32));
        for o in self.cblob_outlines(c) {
            let ol = self.ols.get(o);
            let mut pos = ol.start;
            for &s in &ol.steps {
                if pos.x as f32 >= leftx && pos.x as f32 <= rightx {
                    let y = pos.y as f32;
                    if y < ymin {
                        ymin = y;
                    }
                    if y > ymax {
                        ymax = y;
                    }
                }
                pos += STEP_COORDS[s as usize];
            }
        }
        (ymin, ymax)
    }
    /// `find_cblob_hlimits`
    pub fn find_cblob_hlimits(&self, c: u32, bottomy: f32, topy: f32) -> (f32, f32) {
        let (mut xmin, mut xmax) = (i32::MAX as f32, -(i32::MAX as f32));
        for o in self.cblob_outlines(c) {
            let ol = self.ols.get(o);
            let mut pos = ol.start;
            for &s in &ol.steps {
                if pos.y as f32 >= bottomy && pos.y as f32 <= topy {
                    let x = pos.x as f32;
                    if x < xmin {
                        xmin = x;
                    }
                    if x > xmax {
                        xmax = x;
                    }
                }
                pos += STEP_COORDS[s as usize];
            }
        }
        (xmin, xmax)
    }

    /// `BLOBNBOX::chop`: `start` .. `end` (iterators) joined blobs; fake pieces are added
    /// after the `end` iterator (add_after_stay_put).
    pub fn chop(&mut self, id: u32, start_it: &EIt, end_it: &mut EIt, xheight: f32) {
        let bx = self.bb[id as usize].bx;
        let blobcount = (bx.width() as f32 / xheight).floor() as i16 as i32;
        if blobcount > 1 && self.bb[id as usize].cblob != NIL {
            let blobwidth = (bx.width() + 1) as f32 / blobcount as f32;
            let mut rightx = bx.r as f32;
            let mut blobindex = blobcount - 1;
            while blobindex >= 0 {
                let (mut ymin, mut ymax) = (i32::MAX as f32, -(i32::MAX as f32));
                let mut it = *start_it;
                loop {
                    let blob = it.data();
                    let cb = self.bb[blob as usize].cblob;
                    let (tmin, tmax) = self.find_cblob_vlimits(cb, rightx - blobwidth, rightx);
                    it.forward(&self.bbl);
                    // UpdateRange(test_ymin, test_ymax, &ymin, &ymax)
                    if tmin < ymin {
                        ymin = tmin;
                    }
                    if tmax > ymax {
                        ymax = tmax;
                    }
                    if blob == end_it.data() {
                        break;
                    }
                }
                if ymin < ymax {
                    let mut leftx = (rightx - blobwidth).floor() as i16 as i32;
                    if leftx < bx.l {
                        leftx = bx.l;
                    }
                    let bl = ICoord::new(leftx, ymin.floor() as i16 as i32);
                    let tr = ICoord::new(rightx.ceil() as i16 as i32, ymax.ceil() as i16 as i32);
                    if blobindex == 0 {
                        self.bb[id as usize].bx = TBox::from_pts(bl, tr);
                    } else {
                        let nb = self.new_bbox(NIL);
                        let nbx = TBox::from_pts(bl, tr);
                        self.bb[nb as usize].bx = nbx;
                        self.bb[nb as usize].base_char_top = tr.y;
                        self.bb[nb as usize].base_char_bottom = bl.y;
                        end_it.add_after_stay_put(&mut self.bbl, nb);
                    }
                }
                blobindex -= 1;
                rightx -= blobwidth;
            }
        }
    }

    /// `box_next`: box with x-overlap merging (no front chop), the iterator moves to the next blob.
    pub fn box_next(&self, it: &mut EIt) -> TBox {
        let mut blob = it.data();
        let mut result = self.bb[blob as usize].bx;
        loop {
            it.forward(&self.bbl);
            blob = it.data();
            if self.bb[blob as usize].cblob == NIL {
                result.add(&self.bb[blob as usize].bx);
            }
            if !(self.bb[blob as usize].cblob == NIL || self.bb[blob as usize].joined) {
                break;
            }
        }
        result
    }
    /// `box_next_pre_chopped`
    pub fn box_next_pre_chopped(&self, it: &mut EIt) -> TBox {
        let blob = it.data();
        let result = self.bb[blob as usize].bx;
        loop {
            it.forward(&self.bbl);
            if !self.bb[it.data() as usize].joined {
                break;
            }
        }
        result
    }

    // ------------------------------------------------ TO_ROW
    /// `new TO_ROW(blob, top, bottom, row_size)`
    pub fn new_row(&mut self, blob: u32, top: f32, bottom: f32, row_size: f32) -> u32 {
        let bl = self.bbl.new_list();
        let mut r = ToRow::cleared(bl);
        r.y_min = bottom;
        r.y_max = top;
        r.initial_y_min = bottom;
        self.bbl.push_back(bl, blob);
        let mut diff = top - bottom - row_size;
        if diff > 0.0 {
            r.y_max -= diff / 2.0;
            r.y_min += diff / 2.0;
        } else if (top - bottom) * 3.0 < row_size {
            diff = row_size / 3.0 + bottom - top;
            r.y_max += diff / 2.0;
            r.y_min -= diff / 2.0;
        }
        self.rows.push(r);
        self.rowl.add_elem()
    }
    /// Empty TO_ROW (TO_ROW())
    pub fn new_empty_row(&mut self) -> u32 {
        let bl = self.bbl.new_list();
        self.rows.push(ToRow::cleared(bl));
        self.rowl.add_elem()
    }
    /// `TO_ROW::add_blob`
    pub fn row_add_blob(&mut self, row: u32, blob: u32, top: f32, bottom: f32, row_size: f32) {
        let bl = self.rows[row as usize].blobs;
        self.bbl.push_back(bl, blob);
        let r = &mut self.rows[row as usize];
        let allowed = row_size + r.y_min - r.y_max;
        if allowed > 0.0 {
            let mut available = if top > r.y_max { top - r.y_max } else { 0.0 };
            if bottom < r.y_min {
                available += r.y_min - bottom;
            }
            if available > 0.0 {
                available += available;
                if available < allowed {
                    available = allowed;
                }
                if bottom < r.y_min {
                    r.y_min -= (r.y_min - bottom) * allowed / available;
                }
                if top > r.y_max {
                    r.y_max += (top - r.y_max) * allowed / available;
                }
            }
        }
    }
    /// `TO_ROW::insert_blob`
    pub fn row_insert_blob(&mut self, row: u32, blob: u32) {
        let bl = self.rows[row as usize].blobs;
        let mut it = EIt::new(&self.bbl, bl);
        if it.empty(&self.bbl) {
            it.add_before_then_move(&mut self.bbl, blob);
        } else {
            let left = self.bb[blob as usize].bx.l;
            it.mark_cycle_pt();
            while !it.cycled_list(&self.bbl) && self.bb[it.data() as usize].bx.l <= left {
                it.forward(&self.bbl);
            }
            if it.cycled_list(&self.bbl) {
                it.add_to_end(&mut self.bbl, blob);
            } else {
                it.add_before_stay_put(&mut self.bbl, blob);
            }
        }
    }
    /// `TO_ROW::set_parallel_line`
    pub fn row_set_parallel_line(&mut self, row: u32, gradient: f32, new_c: f32, new_error: f32) {
        let n = self.bbl.length(self.rows[row as usize].blobs);
        let r = &mut self.rows[row as usize];
        r.para_c = new_c;
        r.para_error = new_error;
        r.credibility = n as f32 - ToRow::K_ERROR_WEIGHT * new_error;
        r.y_origin = new_c / (1.0 + gradient * gradient).sqrt();
    }
    /// `TO_ROW::compute_vertical_projection`
    pub fn compute_vertical_projection(&mut self, row: u32) {
        if let Some((l, r, proj)) = self.vertical_projection_of(row) {
            let rw = &mut self.rows[row as usize];
            rw.projection_left = l;
            rw.projection_right = r;
            rw.projection = proj;
        }
    }
    /// What `compute_vertical_projection` stores: (projection_left, projection_right, projection); None for a
    /// row without blobs (unchanged).
    pub fn vertical_projection_of(&self, row: u32) -> Option<(i32, i32, Stats)> {
        const PROJECTION_MARGIN: i32 = 10;
        let bl = self.rows[row as usize].blobs;
        let ids = self.bbl.ids(bl);
        if ids.is_empty() {
            return None;
        }
        let mut row_box = self.bb[ids[0] as usize].bx;
        for &b in &ids {
            row_box.add(&self.bb[b as usize].bx);
        }
        let mut proj = Stats::new(0, 1);
        proj.set_range(
            row_box.l - PROJECTION_MARGIN,
            row_box.r + PROJECTION_MARGIN - 1,
        );
        for &b in &ids {
            let cb = self.bb[b as usize].cblob;
            if cb != NIL {
                for o in self.cblob_outlines(cb) {
                    self.vertical_coutline_projection(o, &mut proj);
                }
            }
        }
        Some((
            (row_box.l - PROJECTION_MARGIN) as i16 as i32,
            (row_box.r + PROJECTION_MARGIN) as i16 as i32,
            proj,
        ))
    }
    /// `vertical_coutline_projection`
    pub fn vertical_coutline_projection(&self, o: u32, stats: &mut Stats) {
        let ol = self.ols.get(o);
        let mut pos = ol.start;
        for &s in &ol.steps {
            let st = STEP_COORDS[s as usize];
            if st.x > 0 {
                stats.add(pos.x, -pos.y);
            } else if st.x < 0 {
                stats.add(pos.x - 1, pos.y);
            }
            pos += st;
        }
        for c in self.ols.links.ids(ol.children) {
            self.vertical_coutline_projection(c, stats);
        }
    }

    /// `BLOBNBOX::rotate_box(rotation)`: box only (and base character bounds for diacritics)
    pub fn rotate_box(&mut self, b: u32, rotation: FCoord) {
        let x = &mut self.bb[b as usize];
        if x.is_diacritic() {
            let mut top_pt = ICoord::new((x.bx.l + x.bx.r) / 2, x.base_char_top);
            let mut bottom_pt = ICoord::new(top_pt.x, x.base_char_bottom);
            top_pt.rotate(rotation);
            x.base_char_top = top_pt.y;
            bottom_pt.rotate(rotation);
            x.base_char_bottom = bottom_pt.y;
            x.bx.rotate(rotation);
        } else {
            x.bx.rotate(rotation);
            let bx = x.bx;
            x.set_diacritic_box(bx);
        }
    }
    /// `BLOBNBOX::reflect_box_in_y_axis`
    pub fn reflect_box_in_y_axis(&mut self, b: u32) {
        let x = &mut self.bb[b as usize];
        let left = -x.bx.r;
        x.bx.r = -x.bx.l;
        x.bx.l = left;
    }

    /// `SizeFilterBlobs(min_height, max_height, src, noise, small, medium, large)` (ReInit as a side effect)
    fn size_filter_blobs(
        &mut self,
        min_height: i32,
        max_height: i32,
        src: ListId,
        noise: ListId,
        small: ListId,
        medium: ListId,
        large: ListId,
    ) {
        let mut noise_it = EIt::new(&self.bbl, noise);
        let mut small_it = EIt::new(&self.bbl, small);
        let mut medium_it = EIt::new(&self.bbl, medium);
        let mut large_it = EIt::new(&self.bbl, large);
        let mut src_it = EIt::new(&self.bbl, src);
        while !src_it.empty(&self.bbl) {
            let blob = src_it.extract(&mut self.bbl);
            self.reinit(blob);
            let (width, height) = (
                self.bb[blob as usize].bx.width(),
                self.bb[blob as usize].bx.height(),
            );
            if height < min_height && (width < min_height || width > max_height) {
                noise_it.add_after_then_move(&mut self.bbl, blob);
            } else if height > max_height {
                large_it.add_after_then_move(&mut self.bbl, blob);
            } else if height < min_height {
                small_it.add_after_then_move(&mut self.bbl, blob);
            } else {
                medium_it.add_after_then_move(&mut self.bbl, blob);
            }
            src_it.forward(&self.bbl);
        }
    }
    /// `TO_BLOCK::ReSetAndReFilterBlobs`
    pub fn re_set_and_re_filter_blobs(&mut self, tb: u32) {
        const K_MIN_MEDIUM_SIZE_RATIO: f64 = 0.25;
        const K_MAX_MEDIUM_SIZE_RATIO: f64 = 4.0;
        let t = &self.to_blocks[tb as usize];
        let min_height =
            super::geom::int_cast_rounded(K_MIN_MEDIUM_SIZE_RATIO * t.line_size as f64);
        let max_height =
            super::geom::int_cast_rounded(K_MAX_MEDIUM_SIZE_RATIO * t.line_size as f64);
        let (blobs, large_blobs, small_blobs, noise_blobs) =
            (t.blobs, t.large_blobs, t.small_blobs, t.noise_blobs);
        let noise_list = self.bbl.new_list();
        let small_list = self.bbl.new_list();
        let medium_list = self.bbl.new_list();
        let large_list = self.bbl.new_list();
        for src in [blobs, large_blobs, small_blobs, noise_blobs] {
            self.size_filter_blobs(
                min_height,
                max_height,
                src,
                noise_list,
                small_list,
                medium_list,
                large_list,
            );
        }
        EIt::new(&self.bbl, blobs).add_list_after(&mut self.bbl, medium_list);
        EIt::new(&self.bbl, large_blobs).add_list_after(&mut self.bbl, large_list);
        EIt::new(&self.bbl, small_blobs).add_list_after(&mut self.bbl, small_list);
        EIt::new(&self.bbl, noise_blobs).add_list_after(&mut self.bbl, noise_list);
    }

    /// `BLOBNBOX::NeighbourGaps`: neighbour gap per direction (INT16_MAX if there is no neighbour)
    pub fn neighbour_gaps(&self, b: u32) -> [i32; 4] {
        let x = &self.bb[b as usize];
        let mut gaps = [i16::MAX as i32; 4];
        for (dir, g) in gaps.iter_mut().enumerate() {
            let n = x.neighbours[dir];
            if n != NIL {
                let nb = &self.bb[n as usize].bx;
                *g = if dir == BND_LEFT || dir == BND_RIGHT {
                    x.bx.x_gap(nb)
                } else {
                    x.bx.y_gap(nb)
                };
            }
        }
        gaps
    }
    /// `BLOBNBOX::MinMaxGapsClipped` -> (h_min, h_max, v_min, v_max)
    pub fn min_max_gaps_clipped(&self, b: u32) -> (i32, i32, i32, i32) {
        let bx = self.bb[b as usize].bx;
        let max_dimension = bx.width().max(bx.height());
        let gaps = self.neighbour_gaps(b);
        let h_min = gaps[BND_LEFT].min(gaps[BND_RIGHT]);
        let mut h_max = gaps[BND_LEFT].max(gaps[BND_RIGHT]);
        if h_max > max_dimension && h_min < max_dimension {
            h_max = h_min;
        }
        let v_min = gaps[BND_ABOVE].min(gaps[BND_BELOW]);
        let mut v_max = gaps[BND_ABOVE].max(gaps[BND_BELOW]);
        if v_max > max_dimension && v_min < max_dimension {
            v_max = v_min;
        }
        (h_min, h_max, v_min, v_max)
    }
    /// `BLOBNBOX::CleanNeighbours` (single blob)
    pub fn clean_neighbours(&mut self, b: u32) {
        for dir in 0..4 {
            let n = self.bb[b as usize].neighbours[dir];
            if n != NIL && self.bb[n as usize].deletable_noise() {
                self.bb[b as usize].neighbours[dir] = NIL;
                self.bb[b as usize].good_stroke_neighbours[dir] = false;
            }
        }
    }
    /// `BLOBNBOX::DefiniteIndividualFlow`
    pub fn definite_individual_flow(&mut self, b: u32) -> bool {
        match self.definite_individual_flow_of(b) {
            Some((v, hz)) => {
                self.bb[b as usize].vert_possible = v;
                self.bb[b as usize].horz_possible = hz;
                true
            }
            None => false,
        }
    }
    /// The decision of `DefiniteIndividualFlow`: Some((vert_possible, horz_possible)) when it returns true.
    pub fn definite_individual_flow_of(&self, b: u32) -> Option<(bool, bool)> {
        const K_DEFINITE_ASPECT_RATIO: f64 = 2.0;
        const K_COMPLEX_SHAPE_PERIMETER_RATIO: f64 = 1.5;
        let c = self.bb[b as usize].cblob;
        if c == NIL {
            return None;
        }
        let bx = self.bb[b as usize].bx;
        let box_perimeter = 2 * (bx.height() + bx.width());
        if bx.width() as f64 > bx.height() as f64 * K_DEFINITE_ASPECT_RATIO {
            let mut perimeter = self.cblob_perimeter(c);
            let vsw = self.bb[b as usize].vert_stroke_width;
            if vsw > 0.0 || perimeter <= 0 {
                perimeter = (perimeter as f32 - 2.0 * vsw) as i32;
            } else {
                perimeter -= 4 * self.cblob_area(c) / perimeter;
            }
            perimeter -= 2 * bx.width();
            if perimeter as f64 > K_COMPLEX_SHAPE_PERIMETER_RATIO * box_perimeter as f64 {
                return Some((false, true));
            }
        }
        if bx.height() as f64 > bx.width() as f64 * K_DEFINITE_ASPECT_RATIO {
            let mut perimeter = self.cblob_perimeter(c);
            let hsw = self.bb[b as usize].horz_stroke_width;
            if hsw > 0.0 || perimeter <= 0 {
                perimeter = (perimeter as f32 - 2.0 * hsw) as i32;
            } else {
                perimeter -= 4 * self.cblob_area(c) / perimeter;
            }
            perimeter -= 2 * bx.height();
            if perimeter as f64 > K_COMPLEX_SHAPE_PERIMETER_RATIO * box_perimeter as f64 {
                return Some((true, false));
            }
        }
        None
    }
    /// `BLOBNBOX::BoundsWithinLimits(left, right)`
    pub fn bounds_within_limits(&self, b: u32, left: i32, right: i32) -> TBox {
        let x = &self.bb[b as usize];
        let mut top = x.bx.t as f32;
        let mut bottom = x.bx.b as f32;
        if x.cblob != NIL {
            let (ymin, ymax) =
                self.find_cblob_limits(x.cblob, left as f32, right as f32, FCoord::new(1.0, 0.0));
            bottom = ymin;
            top = ymax;
        }
        if top < bottom {
            top = x.bx.t as f32;
            bottom = x.bx.b as f32;
        }
        // TBOX(FCOORD): floor/ceil
        let p1 = FCoord::new(left as f32, bottom);
        let p2 = FCoord::new(right as f32, top);
        let b1 = TBox {
            l: p1.x.floor() as i16 as i32,
            b: p1.y.floor() as i16 as i32,
            r: p1.x.ceil() as i16 as i32,
            t: p1.y.ceil() as i16 as i32,
        };
        let b2 = TBox {
            l: p2.x.floor() as i16 as i32,
            b: p2.y.floor() as i16 as i32,
            r: p2.x.ceil() as i16 as i32,
            t: p2.y.ceil() as i16 as i32,
        };
        b1.union(&b2)
    }

    // ------------------------------------------------ TO_BLOCK
    /// `BLOBNBOX::CleanNeighbours(list)`: cleans deletable noise neighbours
    pub fn clean_neighbours_list(&mut self, l: ListId) {
        for b in self.bbl.ids(l) {
            for dir in 0..4 {
                let n = self.bb[b as usize].neighbours[dir];
                if n != NIL && self.bb[n as usize].deletable_noise() {
                    self.bb[b as usize].neighbours[dir] = NIL;
                    self.bb[b as usize].good_stroke_neighbours[dir] = false;
                }
            }
        }
    }
    /// `BLOBNBOX::DeleteNoiseBlobs(list)`: removes orphaned noise blobs from the list
    pub fn delete_noise_blobs(&mut self, l: ListId) {
        let mut it = EIt::new(&self.bbl, l);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.bbl) {
            let b = it.data();
            if self.bb[b as usize].deletable_noise() {
                it.extract(&mut self.bbl);
                self.bb[b as usize].cblob = NIL;
            }
            it.forward(&self.bbl);
        }
    }
    /// `BLOBNBOX::rotate(rotation)`: the C_BLOB and the box are rotated, the box is recomputed from the blob
    pub fn rotate_blob(&mut self, b: u32, rotation: FCoord) {
        let c = self.bb[b as usize].cblob;
        if c != NIL {
            let ol = self.cblobs[c as usize].outlines;
            self.ols.rotate_outline_list(ol, rotation);
        }
        self.rotate_box(b, rotation);
        if c != NIL {
            self.compute_bounding_box(b);
        }
    }
    /// `TO_BLOCK::rotate(rotation)`: all blob lists and the block polygon are rotated; the median size is updated
    pub fn to_block_rotate(&mut self, tb: u32, rotation: FCoord) {
        let t = &self.to_blocks[tb as usize];
        let lists = [
            t.blobs,
            t.underlines,
            t.noise_blobs,
            t.small_blobs,
            t.large_blobs,
        ];
        for l in lists {
            for b in self.bbl.ids(l) {
                self.rotate_blob(b, rotation);
            }
        }
        let block = self.to_blocks[tb as usize].block;
        super::colfind::block_rotate(self, block, rotation);
        let bbx = self.ocr.blocks[block as usize].bx;
        let mut widths = Stats::new(0, bbx.width() - 1);
        let mut heights = Stats::new(0, bbx.height() - 1);
        for b in self.bbl.ids(self.to_blocks[tb as usize].blobs) {
            widths.add(self.bb[b as usize].bx.width(), 1);
            heights.add(self.bb[b as usize].bx.height(), 1);
        }
        self.ocr.blocks[block as usize].median_size = (
            (widths.median() + 0.5) as i32,
            (heights.median() + 0.5) as i32,
        );
    }
    /// `TO_BLOCK::DeleteUnownedNoise`
    pub fn to_block_delete_unowned_noise(&mut self, tb: u32) {
        let t = &self.to_blocks[tb as usize];
        let lists = [t.blobs, t.small_blobs, t.noise_blobs, t.large_blobs];
        for &l in &lists {
            self.clean_neighbours_list(l);
        }
        for &l in &lists {
            self.delete_noise_blobs(l);
        }
    }

    pub fn new_to_block(&mut self, block: u32) -> u32 {
        let tb = ToBlock {
            block,
            blobs: self.bbl.new_list(),
            underlines: self.bbl.new_list(),
            noise_blobs: self.bbl.new_list(),
            small_blobs: self.bbl.new_list(),
            large_blobs: self.bbl.new_list(),
            rows: self.rowl.new_list(),
            pitch_decision: PitchType::Dunno,
            line_spacing: 0.0,
            line_size: 0.0,
            max_blob_size: 0.0,
            baseline_offset: 0.0,
            xheight: 0.0,
            fixed_pitch: 0.0,
            kern_size: 0.0,
            space_size: 0.0,
            min_space: 0,
            max_nonspace: 0,
            fp_space: 0.0,
            fp_nonsp: 0.0,
            pr_space: 0.0,
            pr_nonsp: 0.0,
            key_row: NIL,
        };
        self.to_blocks.push(tb);
        let id = self.tbl.add_elem();
        debug_assert_eq!(id as usize, self.to_blocks.len() - 1);
        id
    }
}

/// `blob_x_order`
pub fn blob_x_order(h: &Heap, a: u32, b: u32) -> i32 {
    let (la, lb) = (h.bb[a as usize].bx.l, h.bb[b as usize].bx.l);
    if la < lb {
        -1
    } else if la > lb {
        1
    } else {
        0
    }
}
