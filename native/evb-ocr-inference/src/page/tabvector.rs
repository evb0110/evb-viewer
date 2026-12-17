// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/tabvector.cpp, src/textord/tabvector.h
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! tabvector.h/.cpp port: TabVector (tab stop / separator line vector) and TabConstraint.
//!
//! Storage: all TabVectors live in the `TabVectors::v` arena. `TabVector_LIST` (ELIST2) membership
//! is kept with `TabVectors::l` (doubly linked `Links`), `boxes_` (BLOBNBOX_CLIST) with `TabVectors::bl` and `partners_`
//! (TabVector_CLIST) with the `TabVectors::pl` cons lists; TabConstraint_LISTs are held with the `cons` arena and `cl`
//! BLOBNBOXes are `Heap::bb[id]`; functions that need blob info take `bb: &[BlobNBox]`.
//! TabFind-specific callbacks (`Evaluate`) are provided through the `TabFinder` trait.
//!
//! ICOORD is 16 bit: values written to endpoints wrap to i16 as in C++.
#![allow(dead_code)]

use super::bbgrid::{BBGrid, GridSearch};
use super::blobbox::{BlobNBox, FlowType, RegionType};
use super::elist::{CLinks, EIt, Links, ListId, NIL};
use super::geom::{DetLineFit, FCoord, ICoord, Stats, TBox, int_cast_rounded};

// tabvector.cpp constants
const K_GUTTER_MULTIPLE: i32 = 4;
const K_GUTTER_TO_NEIGHBOUR_RATIO: i32 = 3;
const K_SIMILAR_VECTOR_DIST: i32 = 10;
const K_SIMILAR_RAGGED_DIST: i32 = 50;
const K_MAX_FILLIN_MULTIPLE: i32 = 11;
const K_MIN_GUTTER_FRACTION: f64 = 0.5;
const K_LINE_COUNT_RECIPROCAL: f64 = 4.0;
const K_MIN_ALIGNED_GUTTER: f64 = 0.25;
const K_MIN_RAGGED_GUTTER: f64 = 1.5;
/// textord_tabvector_vertical_gap_fraction
pub const TEXTORD_TABVECTOR_VERTICAL_GAP_FRACTION: f64 = 0.5;
/// textord_tabvector_vertical_box_ratio
pub const TEXTORD_TABVECTOR_VERTICAL_BOX_RATIO: f64 = 0.5;

/// ICOORD component (int16) wrapping
#[inline]
pub fn w16(v: i32) -> i32 {
    v as i16 as i32
}
#[inline]
fn ic(x: i32, y: i32) -> ICoord {
    ICoord::new(w16(x), w16(y))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TabAlignment {
    #[default]
    LeftAligned,
    LeftRagged,
    CenterJustified,
    RightAligned,
    RightRagged,
    Separator,
}

pub const K_ALIGNMENT_NAMES: [&str; 6] = [
    "Left Aligned",
    "Left Ragged",
    "Center",
    "Right Aligned",
    "Right Ragged",
    "Separator",
];

/// Functions of TabFind called inside `Evaluate`. `tvs`: the current state of the vectors (for LeftEdgeForBox etc.).
pub trait TabFinder {
    /// `GutterWidthAndNeighbourGap(tab_x, max_gutter, left, bbox, &gutter_width, &neighbour_gap)`
    fn gutter_width_and_neighbour_gap(
        &mut self,
        tvs: &TabVectors,
        tab_x: i32,
        max_gutter: i32,
        left: bool,
        bbox: u32,
    ) -> (i32, i32);
    /// `GutterWidth(bottom_y, top_y, v, ignore_unmergeables, max_gutter_width, &required_shift)`:
    /// (gutter, required_shift)
    fn gutter_width(
        &mut self,
        tvs: &TabVectors,
        bottom_y: i32,
        top_y: i32,
        v: &TabVector,
        ignore_unmergeables: bool,
        max_gutter_width: i32,
    ) -> (i32, i32);
}

/// TabVector
#[derive(Clone, Debug)]
pub struct TabVector {
    pub startpt: ICoord,
    pub endpt: ICoord,
    pub extended_ymin: i32,
    pub extended_ymax: i32,
    pub sort_key: i32,
    pub percent_score: i32,
    pub mean_width: i32,
    pub needs_refit: bool,
    pub needs_evaluation: bool,
    pub intersects_other_lines: bool,
    pub alignment: TabAlignment,
    /// BLOBNBOX_CLIST (inside `TabVectors::bl`)
    pub boxes: ListId,
    /// TabVector_CLIST (inside `TabVectors::pl`)
    pub partners: ListId,
    /// TabConstraint_LIST* (inside `TabVectors::cl`; NIL = nullptr)
    pub top_constraints: ListId,
    pub bottom_constraints: ListId,
    /// whether it was `delete`d (stays in the arena)
    pub deleted: bool,
}

impl TabVector {
    pub fn is_left_tab(&self) -> bool {
        matches!(
            self.alignment,
            TabAlignment::LeftAligned | TabAlignment::LeftRagged
        )
    }
    pub fn is_right_tab(&self) -> bool {
        matches!(
            self.alignment,
            TabAlignment::RightAligned | TabAlignment::RightRagged
        )
    }
    pub fn is_separator(&self) -> bool {
        self.alignment == TabAlignment::Separator
    }
    pub fn is_center_tab(&self) -> bool {
        self.alignment == TabAlignment::CenterJustified
    }
    pub fn is_ragged(&self) -> bool {
        matches!(
            self.alignment,
            TabAlignment::LeftRagged | TabAlignment::RightRagged
        )
    }
    pub fn is_left_of(&self, o: &TabVector) -> bool {
        self.sort_key < o.sort_key
    }

    /// `XAtY(y)`
    pub fn x_at_y(&self, y: i32) -> i32 {
        let height = self.endpt.y - self.startpt.y;
        if height != 0 {
            (y - self.startpt.y) * (self.endpt.x - self.startpt.x) / height + self.startpt.x
        } else {
            self.startpt.x
        }
    }
    /// `VOverlap(other)`
    pub fn v_overlap(&self, o: &TabVector) -> i32 {
        o.endpt.y.min(self.endpt.y) - o.startpt.y.max(self.startpt.y)
    }
    /// `VOverlap(top_y, bottom_y)`
    pub fn v_overlap_y(&self, top_y: i32, bottom_y: i32) -> i32 {
        top_y.min(self.endpt.y) - bottom_y.max(self.startpt.y)
    }
    /// `ExtendedOverlap`
    pub fn extended_overlap(&self, top_y: i32, bottom_y: i32) -> i32 {
        top_y.min(self.extended_ymax) - bottom_y.max(self.extended_ymin)
    }

    /// `SortKey(vertical, x, y)`: ICOORD(x, y) * vertical
    pub fn sort_key_of(vertical: ICoord, x: i32, y: i32) -> i32 {
        ic(x, y).cross(vertical)
    }
    /// `XAtY(vertical, sort_key, y)` (static)
    pub fn x_at_y_key(vertical: ICoord, sort_key: i32, y: i32) -> i32 {
        if vertical.y != 0 {
            (vertical.x * y + sort_key) / vertical.y
        } else {
            sort_key
        }
    }
    /// `SortVectorsByKey`
    pub fn sort_vectors_by_key(a: &TabVector, b: &TabVector) -> i32 {
        a.sort_key - b.sort_key
    }

    /// `SetYStart`
    pub fn set_y_start(&mut self, start_y: i32) {
        let x = self.x_at_y(start_y);
        self.startpt = ic(x, start_y);
    }
    /// `SetYEnd`
    pub fn set_y_end(&mut self, end_y: i32) {
        let x = self.x_at_y(end_y);
        self.endpt = ic(x, end_y);
    }
    /// `XYFlip`
    pub fn xy_flip(&mut self) {
        self.startpt = ICoord::new(self.startpt.y, self.startpt.x);
        self.endpt = ICoord::new(self.endpt.y, self.endpt.x);
    }
    /// `ReflectInYAxis`
    pub fn reflect_in_y_axis(&mut self) {
        self.startpt.x = w16(-self.startpt.x);
        self.endpt.x = w16(-self.endpt.x);
        self.sort_key = -self.sort_key;
        self.alignment = match self.alignment {
            TabAlignment::LeftAligned => TabAlignment::RightAligned,
            TabAlignment::RightAligned => TabAlignment::LeftAligned,
            TabAlignment::LeftRagged => TabAlignment::RightRagged,
            TabAlignment::RightRagged => TabAlignment::LeftRagged,
            a => a,
        };
    }
    /// `Rotate`: rotates the endpoints, swapping start/end if needed.
    pub fn rotate(&mut self, rotation: FCoord) {
        self.startpt.rotate(rotation);
        self.endpt.rotate(rotation);
        let dx = self.endpt.x - self.startpt.x;
        let dy = self.endpt.y - self.startpt.y;
        if (dy < 0 && dy.abs() > dx.abs()) || (dx < 0 && dx.abs() > dy.abs()) {
            std::mem::swap(&mut self.startpt, &mut self.endpt);
        }
    }
}

/// TabConstraint
#[derive(Clone, Copy, Debug)]
pub struct TabConstraint {
    pub vector: u32,
    pub is_top: bool,
    pub y_min: i32,
    pub y_max: i32,
}

/// TabVector store and lists.
#[derive(Clone, Debug)]
pub struct TabVectors {
    pub v: Vec<TabVector>,
    /// TabVector_LIST membership (ELIST2)
    pub l: Links,
    /// BLOBNBOX_CLISTs (boxes_ and the temporary good_points lists)
    pub bl: CLinks,
    /// TabVector_CLISTs (partners_)
    pub pl: CLinks,
    pub cons: Vec<TabConstraint>,
    /// TabConstraint_LISTs (ELIST)
    pub cl: Links,
    /// `textord_tabvector_vertical_gap_fraction`
    pub vertical_gap_fraction: f64,
    /// `textord_tabvector_vertical_box_ratio`
    pub vertical_box_ratio: f64,
}

impl Default for TabVectors {
    fn default() -> Self {
        TabVectors::new()
    }
}

impl TabVectors {
    pub fn new() -> TabVectors {
        TabVectors {
            v: Vec::new(),
            l: Links::new(true),
            bl: CLinks::new(),
            pl: CLinks::new(),
            cons: Vec::new(),
            cl: Links::new(false),
            vertical_gap_fraction: TEXTORD_TABVECTOR_VERTICAL_GAP_FRACTION,
            vertical_box_ratio: TEXTORD_TABVECTOR_VERTICAL_BOX_RATIO,
        }
    }
    /// New empty TabVector_LIST
    pub fn new_list(&mut self) -> ListId {
        self.l.new_list()
    }
    /// New BLOBNBOX_CLIST (e.g. good_points)
    pub fn new_box_list(&mut self) -> ListId {
        self.bl.new_list()
    }

    fn alloc(&mut self, extended_ymin: i32, extended_ymax: i32, alignment: TabAlignment) -> u32 {
        let boxes = self.bl.new_list();
        let partners = self.pl.new_list();
        self.v.push(TabVector {
            startpt: ICoord::default(),
            endpt: ICoord::default(),
            extended_ymin,
            extended_ymax,
            sort_key: 0,
            percent_score: 0,
            mean_width: 0,
            needs_refit: true,
            needs_evaluation: true,
            intersects_other_lines: false,
            alignment,
            boxes,
            partners,
            top_constraints: NIL,
            bottom_constraints: NIL,
            deleted: false,
        });
        self.l.add_elem()
    }

    /// Special constructor `TabVector(extended_ymin, extended_ymax, alignment, boxes)`: the `boxes` list is consumed.
    pub fn new_vector(
        &mut self,
        extended_ymin: i32,
        extended_ymax: i32,
        alignment: TabAlignment,
        boxes: ListId,
    ) -> u32 {
        let id = self.alloc(extended_ymin, extended_ymax, alignment);
        let my = self.v[id as usize].boxes;
        let mut it = self.bl.it(my);
        it.add_list_after(&mut self.bl.l, boxes);
        id
    }

    /// `FitVector`: None if it fails (the vector is deleted). If not ragged, adds a contribution to vertical_x/y.
    pub fn fit_vector(
        &mut self,
        bb: &[BlobNBox],
        alignment: TabAlignment,
        vertical: ICoord,
        extended_start_y: i32,
        extended_end_y: i32,
        good_points: ListId,
        vertical_x: &mut i32,
        vertical_y: &mut i32,
    ) -> Option<u32> {
        let id = self.new_vector(extended_start_y, extended_end_y, alignment, good_points);
        if !self.fit(bb, id, vertical, false) {
            self.v[id as usize].deleted = true;
            return None;
        }
        let t = &self.v[id as usize];
        if !t.is_ragged() {
            let vert = ic(t.endpt.x - t.startpt.x, t.endpt.y - t.startpt.y);
            let weight = self.bl.length(t.boxes);
            *vertical_x += vert.x * weight;
            *vertical_y += vert.y * weight;
        }
        Some(id)
    }

    /// `TabVector(src, alignment, vertical_skew, blob)`: ragged copy.
    pub fn new_ragged_copy(
        &mut self,
        bb: &[BlobNBox],
        src: u32,
        alignment: TabAlignment,
        vertical_skew: ICoord,
        blob: u32,
    ) -> u32 {
        let (ymin, ymax) = (
            self.v[src as usize].extended_ymin,
            self.v[src as usize].extended_ymax,
        );
        let id = self.alloc(ymin, ymax, alignment);
        let boxes = self.v[id as usize].boxes;
        self.bl.push_back(boxes, blob);
        let bx = bb[blob as usize].bx;
        let t = &mut self.v[id as usize];
        if t.is_left_tab() {
            t.startpt = bx.botleft();
            t.endpt = bx.topleft();
        } else {
            t.startpt = bx.botright();
            t.endpt = bx.topright();
        }
        t.sort_key = TabVector::sort_key_of(
            vertical_skew,
            (t.startpt.x + t.endpt.x) / 2,
            (t.startpt.y + t.endpt.y) / 2,
        );
        id
    }

    /// `ShallowCopy`
    pub fn shallow_copy(&mut self, src: u32) -> u32 {
        let id = self.alloc(0, 0, TabAlignment::LeftAligned);
        let s = self.v[src as usize].clone();
        let t = &mut self.v[id as usize];
        t.needs_refit = false;
        t.needs_evaluation = false;
        t.startpt = s.startpt;
        t.endpt = s.endpt;
        t.alignment = s.alignment;
        t.extended_ymax = s.extended_ymax;
        t.extended_ymin = s.extended_ymin;
        t.intersects_other_lines = s.intersects_other_lines;
        id
    }

    pub fn box_count(&self, id: u32) -> i32 {
        self.bl.length(self.v[id as usize].boxes)
    }
    pub fn partnerless(&self, id: u32) -> bool {
        self.pl.empty(self.v[id as usize].partners)
    }
    /// `Freeze`
    pub fn freeze(&mut self, id: u32) {
        let b = self.v[id as usize].boxes;
        self.bl.clear(b);
    }

    /// `ExtendToBox`
    pub fn extend_to_box(&mut self, bb: &[BlobNBox], id: u32, new_blob: u32) {
        let new_box = bb[new_blob as usize].bx;
        let l = self.v[id as usize].boxes;
        let mut it = self.bl.it(l);
        if !it.empty(&self.bl.l) {
            let mut blob = self.bl.it_data(&it);
            let mut bx = bb[blob as usize].bx;
            while !it.at_last(&self.bl.l) && bx.t <= new_box.t {
                if blob == new_blob {
                    return;
                }
                it.forward(&self.bl.l);
                blob = self.bl.it_data(&it);
                bx = bb[blob as usize].bx;
            }
            if bx.t >= new_box.t {
                self.bl.add_before_stay_put(&mut it, new_blob);
                self.v[id as usize].needs_refit = true;
                return;
            }
        }
        self.v[id as usize].needs_refit = true;
        self.bl.add_after_stay_put(&mut it, new_blob);
    }

    // ------------------------------------------------------------ TabConstraint

    fn new_constraint(&mut self, vector: u32, is_top: bool) -> u32 {
        let t = &self.v[vector as usize];
        let (y_min, y_max) = if is_top {
            (t.endpt.y, t.extended_ymax)
        } else {
            (t.extended_ymin, t.startpt.y)
        };
        self.cons.push(TabConstraint {
            vector,
            is_top,
            y_min,
            y_max,
        });
        self.cl.add_elem()
    }
    /// `TabConstraint::CreateConstraint`
    pub fn create_constraint(&mut self, vector: u32, is_top: bool) {
        let c = self.new_constraint(vector, is_top);
        let list = self.cl.new_list();
        self.cl.push_back(list, c);
        if is_top {
            self.v[vector as usize].top_constraints = list;
        } else {
            self.v[vector as usize].bottom_constraints = list;
        }
    }
    /// `TabConstraint::GetConstraints`
    fn get_constraints(&self, list: ListId, y_min: &mut i32, y_max: &mut i32) {
        for c in self.cl.ids(list) {
            let k = &self.cons[c as usize];
            *y_min = (*y_min).max(k.y_min);
            *y_max = (*y_max).min(k.y_max);
        }
    }
    /// `TabConstraint::CompatibleConstraints`
    pub fn compatible_constraints(&self, list1: ListId, list2: ListId) -> bool {
        if list1 == list2 {
            return false;
        }
        let mut y_min = -i32::MAX;
        let mut y_max = i32::MAX;
        self.get_constraints(list1, &mut y_min, &mut y_max);
        self.get_constraints(list2, &mut y_min, &mut y_max);
        y_max >= y_min
    }
    /// `TabConstraint::MergeConstraints` (list2 is deleted)
    pub fn merge_constraints(&mut self, list1: ListId, list2: ListId) {
        if list1 == list2 {
            return;
        }
        for c in self.cl.ids(list2) {
            let k = self.cons[c as usize];
            if k.is_top {
                self.v[k.vector as usize].top_constraints = list1;
            } else {
                self.v[k.vector as usize].bottom_constraints = list1;
            }
        }
        let mut it = EIt::new(&self.cl, list1);
        it.add_list_before(&mut self.cl, list2);
    }
    /// `TabConstraint::ApplyConstraints` (the list is deleted)
    pub fn apply_constraint_list(&mut self, list: ListId) {
        let mut y_min = -i32::MAX;
        let mut y_max = i32::MAX;
        self.get_constraints(list, &mut y_min, &mut y_max);
        let y = (y_min + y_max) / 2;
        for c in self.cl.ids(list) {
            let k = self.cons[c as usize];
            let v = &mut self.v[k.vector as usize];
            if k.is_top {
                v.set_y_end(y);
                v.top_constraints = NIL;
            } else {
                v.set_y_start(y);
                v.bottom_constraints = NIL;
            }
        }
        self.cl.clear(list);
    }
    /// `SetupConstraints`
    pub fn setup_constraints(&mut self, id: u32) {
        self.create_constraint(id, false);
        self.create_constraint(id, true);
    }
    /// `SetupPartnerConstraints()`
    pub fn setup_partner_constraints(&mut self, id: u32) {
        let pl = self.v[id as usize].partners;
        let mut it = self.pl.it(pl);
        let mut prev_partner = NIL;
        it.mark_cycle_pt();
        while !it.cycled_list(&self.pl.l) {
            let partner = self.pl.it_data(&it);
            let (pt, pb) = (
                self.v[partner as usize].top_constraints,
                self.v[partner as usize].bottom_constraints,
            );
            if pt == NIL || pb == NIL {
                eprintln!("Impossible: has no constraints");
                it.forward(&self.pl.l);
                continue;
            }
            if prev_partner == NIL {
                let mb = self.v[id as usize].bottom_constraints;
                if self.compatible_constraints(mb, pb) {
                    self.merge_constraints(mb, pb);
                }
            } else {
                let prt = self.v[prev_partner as usize].top_constraints;
                let pb = self.v[partner as usize].bottom_constraints;
                if self.compatible_constraints(prt, pb) {
                    self.merge_constraints(prt, pb);
                }
            }
            prev_partner = partner;
            if it.at_last(&self.pl.l) {
                let mt = self.v[id as usize].top_constraints;
                let pt = self.v[partner as usize].top_constraints;
                if self.compatible_constraints(mt, pt) {
                    self.merge_constraints(mt, pt);
                }
            }
            it.forward(&self.pl.l);
        }
    }
    /// `SetupPartnerConstraints(partner)`
    pub fn setup_partner_constraints_with(&mut self, id: u32, partner: u32) {
        let (mb, pb) = (
            self.v[id as usize].bottom_constraints,
            self.v[partner as usize].bottom_constraints,
        );
        if self.compatible_constraints(mb, pb) {
            self.merge_constraints(mb, pb);
        }
        let (mt, pt) = (
            self.v[id as usize].top_constraints,
            self.v[partner as usize].top_constraints,
        );
        if self.compatible_constraints(mt, pt) {
            self.merge_constraints(mt, pt);
        }
    }
    /// `ApplyConstraints`
    pub fn apply_constraints(&mut self, id: u32) {
        let t = self.v[id as usize].top_constraints;
        if t != NIL {
            self.apply_constraint_list(t);
        }
        let b = self.v[id as usize].bottom_constraints;
        if b != NIL {
            self.apply_constraint_list(b);
        }
    }

    // ------------------------------------------------------------ merging

    /// `MergeSimilarTabVectors(vertical, vectors, grid)`; grid: (BlobGrid, blobs)
    pub fn merge_similar_tab_vectors(
        &mut self,
        bb: &[BlobNBox],
        vertical: ICoord,
        vectors: ListId,
        grid: Option<&BBGrid>,
    ) {
        let mut it1 = EIt::new(&self.l, vectors);
        it1.mark_cycle_pt();
        while !it1.cycled_list(&self.l) {
            let v1 = it1.data();
            let mut it2 = it1;
            it2.forward(&self.l);
            while !it2.at_first(&self.l) {
                let v2 = it2.data();
                if self.similar_to(bb, v2, vertical, v1, grid) {
                    let ex = it1.extract(&mut self.l);
                    self.merge_with(bb, v2, vertical, ex);
                    break;
                }
                it2.forward(&self.l);
            }
            it1.forward(&self.l);
        }
    }

    /// `SimilarTo(vertical, other, grid)` (self = id)
    pub fn similar_to(
        &self,
        bb: &[BlobNBox],
        id: u32,
        vertical: ICoord,
        other: u32,
        grid: Option<&BBGrid>,
    ) -> bool {
        let s = &self.v[id as usize];
        let o = &self.v[other as usize];
        if (s.is_right_tab() && o.is_right_tab()) || (s.is_left_tab() && o.is_left_tab()) {
            if s.extended_overlap(o.extended_ymax, o.extended_ymin) < 0 {
                return false;
            }
            let mut v_scale = vertical.y.abs();
            if v_scale == 0 {
                v_scale = 1;
            }
            if s.sort_key + K_SIMILAR_VECTOR_DIST * v_scale >= o.sort_key
                && s.sort_key - K_SIMILAR_VECTOR_DIST * v_scale <= o.sort_key
            {
                return true;
            }
            if !s.is_ragged()
                || !o.is_ragged()
                || s.sort_key + K_SIMILAR_RAGGED_DIST * v_scale < o.sort_key
                || s.sort_key - K_SIMILAR_RAGGED_DIST * v_scale > o.sort_key
            {
                return false;
            }
            let Some(grid) = grid else {
                return true;
            };
            let mover = if s.is_right_tab() && s.sort_key < o.sort_key {
                s
            } else {
                o
            };
            let top_y = mover.endpt.y;
            let bottom_y = mover.startpt.y;
            let mut left = mover.x_at_y(top_y).min(mover.x_at_y(bottom_y));
            let mut right = mover.x_at_y(top_y).max(mover.x_at_y(bottom_y));
            let shift = (s.sort_key - o.sort_key).abs() / v_scale;
            if s.is_right_tab() {
                right += shift;
            } else {
                left -= shift;
            }
            let mut vsearch = GridSearch::new();
            vsearch.start_vertical_search(grid, left, right, top_y);
            loop {
                let blob = vsearch.next_vertical_search(grid, true);
                if blob == NIL {
                    break;
                }
                let bx = bb[blob as usize].bx;
                if bx.t > bottom_y {
                    return true;
                }
                if bx.b < top_y {
                    continue;
                }
                let mut left_at_box = s.x_at_y(bx.b);
                let mut right_at_box = left_at_box;
                if s.is_right_tab() {
                    right_at_box += shift;
                } else {
                    left_at_box -= shift;
                }
                if right_at_box.min(bx.r) > left_at_box.max(bx.l) {
                    return false;
                }
            }
            return true;
        }
        false
    }

    /// `MergeWith(vertical, other)`: other is merged into this vector and deleted.
    pub fn merge_with(&mut self, bb: &[BlobNBox], id: u32, vertical: ICoord, other: u32) {
        {
            let (a, b) = (self.v[id as usize].clone(), &self.v[other as usize]);
            let (ymin, ymax, oragged, oal) = (
                a.extended_ymin.min(b.extended_ymin),
                a.extended_ymax.max(b.extended_ymax),
                b.is_ragged(),
                b.alignment,
            );
            let t = &mut self.v[id as usize];
            t.extended_ymin = ymin;
            t.extended_ymax = ymax;
            if oragged {
                t.alignment = oal;
            }
        }
        // Merge the box lists (by bottom edge)
        let l1 = self.v[id as usize].boxes;
        let l2 = self.v[other as usize].boxes;
        let mut it1 = self.bl.it(l1);
        let mut it2 = self.bl.it(l2);
        while !it2.empty(&self.bl.l) {
            let bbox2 = self.bl.extract(&mut it2);
            it2.forward(&self.bl.l);
            let box2 = bb[bbox2 as usize].bx;
            if it1.empty(&self.bl.l) {
                // In C++ it1.data() is undefined on an empty list; append to the empty list
                self.bl.add_to_end_it(&mut it1, bbox2);
                continue;
            }
            let mut bbox1 = self.bl.it_data(&it1);
            let mut box1 = bb[bbox1 as usize].bx;
            while box1.b < box2.b && !it1.at_last(&self.bl.l) {
                it1.forward(&self.bl.l);
                bbox1 = self.bl.it_data(&it1);
                box1 = bb[bbox1 as usize].bx;
            }
            if box1.b < box2.b {
                self.bl.add_to_end_it(&mut it1, bbox2);
            } else if bbox1 != bbox2 {
                self.bl.add_before_stay_put(&mut it1, bbox2);
            }
        }
        self.fit(bb, id, vertical, true);
        self.delete(other, id);
    }

    /// `AddPartner`
    pub fn add_partner(&mut self, id: u32, partner: u32) {
        if self.v[id as usize].is_separator() || self.v[partner as usize].is_separator() {
            return;
        }
        let pl = self.v[id as usize].partners;
        let mut it = self.pl.it(pl);
        if !it.empty(&self.pl.l) {
            it.move_to_last(&self.pl.l);
            if self.pl.it_data(&it) == partner {
                return;
            }
        }
        self.pl.add_after_then_move(&mut it, partner);
    }
    /// `IsAPartner`
    pub fn is_a_partner(&self, id: u32, other: u32) -> bool {
        self.pl.items(self.v[id as usize].partners).contains(&other)
    }

    /// `Delete(replacement)`: redirects the partners to replacement (may be NIL) and deletes the vector.
    pub fn delete(&mut self, id: u32, replacement: u32) {
        let pl = self.v[id as usize].partners;
        let mut it = self.pl.it(pl);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.pl.l) {
            let partner = self.pl.it_data(&it);
            let ppl = self.v[partner as usize].partners;
            let mut partner_replacement = replacement;
            let mut p_it = self.pl.it(ppl);
            p_it.mark_cycle_pt();
            while !p_it.cycled_list(&self.pl.l) {
                if self.pl.it_data(&p_it) == partner_replacement {
                    partner_replacement = NIL;
                    break;
                }
                p_it.forward(&self.pl.l);
            }
            p_it.mark_cycle_pt();
            while !p_it.cycled_list(&self.pl.l) {
                if self.pl.it_data(&p_it) == id {
                    self.pl.extract(&mut p_it);
                    if partner_replacement != NIL {
                        self.pl.add_before_stay_put(&mut p_it, partner_replacement);
                    }
                }
                p_it.forward(&self.pl.l);
            }
            if partner_replacement != NIL {
                self.add_partner(partner_replacement, partner);
            }
            it.forward(&self.pl.l);
        }
        let t = &mut self.v[id as usize];
        t.deleted = true;
        let (b, p) = (t.boxes, t.partners);
        self.bl.clear(b);
        self.pl.clear(p);
    }

    // ------------------------------------------------------------ fitting / evaluation

    /// `FitAndEvaluateIfNeeded`
    pub fn fit_and_evaluate_if_needed(
        &mut self,
        bb: &[BlobNBox],
        id: u32,
        vertical: ICoord,
        finder: &mut dyn TabFinder,
    ) {
        if self.v[id as usize].needs_refit {
            self.fit(bb, id, vertical, true);
        }
        if self.v[id as usize].needs_evaluation {
            self.evaluate(bb, id, vertical, finder);
        }
    }

    /// `Evaluate`
    pub fn evaluate(
        &mut self,
        bb: &[BlobNBox],
        id: u32,
        vertical: ICoord,
        finder: &mut dyn TabFinder,
    ) {
        self.v[id as usize].needs_evaluation = false;
        let boxes = self.v[id as usize].boxes;
        let length = self.v[id as usize].endpt.y - self.v[id as usize].startpt.y;
        if length == 0 || self.bl.empty(boxes) {
            self.v[id as usize].percent_score = 0;
            self.print(id, "Zero length in evaluate");
            return;
        }
        let mut mean_height = 0;
        let mut height_count = 0;
        for b in self.bl.items(boxes) {
            mean_height += bb[b as usize].bx.height();
            height_count += 1;
        }
        if height_count > 0 {
            mean_height /= height_count;
        }
        let ragged = self.v[id as usize].is_ragged();
        let mut max_gutter = K_GUTTER_MULTIPLE * mean_height;
        if ragged {
            max_gutter = K_GUTTER_TO_NEIGHBOUR_RATIO * mean_height;
        }
        let mut gutters = Stats::new(0, max_gutter);
        let mut num_deleted_boxes = 0;
        let mut text_on_image = false;
        let mut good_length = 0;
        let mut prev_good_box: Option<TBox> = None;
        let mut it = self.bl.it(boxes);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.bl.l) {
            let bbox = self.bl.it_data(&it);
            let bx = bb[bbox as usize].bx;
            let mid_y = (bx.t + bx.b) / 2;
            let left = self.v[id as usize].is_left_tab();
            let tab_x = self.v[id as usize].x_at_y(mid_y);
            let (gutter_width, neighbour_gap) =
                finder.gutter_width_and_neighbour_gap(self, tab_x, max_gutter, left, bbox);
            if neighbour_gap * K_GUTTER_TO_NEIGHBOUR_RATIO <= gutter_width {
                good_length += bx.t - bx.b;
                gutters.add(gutter_width, 1);
                if let Some(pg) = prev_good_box {
                    let vertical_gap = bx.b - pg.t;
                    let size1 = (pg.area() as f64).sqrt();
                    let size2 = (bx.area() as f64).sqrt();
                    if (vertical_gap as f64) < K_MAX_FILLIN_MULTIPLE as f64 * size1.min(size2) {
                        good_length += vertical_gap;
                    }
                } else {
                    self.v[id as usize].set_y_start(bx.b);
                }
                prev_good_box = Some(bx);
                if bb[bbox as usize].flow == FlowType::TextOnImage {
                    text_on_image = true;
                }
            } else {
                self.bl.extract(&mut it);
                num_deleted_boxes += 1;
            }
            it.forward(&self.bl.l);
        }
        let mut search_top = self.v[id as usize].endpt.y;
        let mut search_bottom = self.v[id as usize].startpt.y;
        let median_gutter = int_cast_rounded(gutters.median());
        if gutters.get_total() > 0 {
            prev_good_box = None;
            let mut it = self.bl.it(boxes);
            it.mark_cycle_pt();
            while !it.cycled_list(&self.bl.l) {
                let bbox = self.bl.it_data(&it);
                let bx = bb[bbox as usize].bx;
                let mid_y = (bx.t + bx.b) / 2;
                let left = self.v[id as usize].is_left_tab();
                let tab_x = self.v[id as usize].x_at_y(mid_y);
                let mut max_gutter = K_GUTTER_MULTIPLE * mean_height;
                if ragged {
                    max_gutter = K_GUTTER_TO_NEIGHBOUR_RATIO * mean_height;
                }
                let (gutter_width, _neighbour_gap) =
                    finder.gutter_width_and_neighbour_gap(self, tab_x, max_gutter, left, bbox);
                if gutter_width as f64 >= median_gutter as f64 * K_MIN_GUTTER_FRACTION {
                    if prev_good_box.is_none() {
                        self.v[id as usize].set_y_start(bx.b);
                        search_bottom = bx.t;
                    }
                    prev_good_box = Some(bx);
                    search_top = bx.b;
                } else {
                    self.bl.extract(&mut it);
                    num_deleted_boxes += 1;
                }
                it.forward(&self.bl.l);
            }
        }
        if let Some(pg) = prev_good_box {
            self.v[id as usize].set_y_end(pg.t);
            let length = self.v[id as usize].endpt.y - self.v[id as usize].startpt.y;
            self.v[id as usize].percent_score = 100 * good_length / length;
            if num_deleted_boxes > 0 {
                self.v[id as usize].needs_refit = true;
                self.fit_and_evaluate_if_needed(bb, id, vertical, finder);
                if self.bl.empty(boxes) {
                    return;
                }
            }
            if search_bottom > search_top {
                search_bottom = self.v[id as usize].startpt.y;
                search_top = self.v[id as usize].endpt.y;
            }
            let mut min_gutter_width = K_LINE_COUNT_RECIPROCAL / self.bl.length(boxes) as f64;
            min_gutter_width += if self.v[id as usize].is_ragged() {
                K_MIN_RAGGED_GUTTER
            } else {
                K_MIN_ALIGNED_GUTTER
            };
            min_gutter_width *= mean_height as f64;
            let mut max_gutter_width = int_cast_rounded(min_gutter_width) + 1;
            if median_gutter > max_gutter_width {
                max_gutter_width = median_gutter;
            }
            let (gutter_width, _required_shift) = finder.gutter_width(
                self,
                search_bottom,
                search_top,
                &self.v[id as usize],
                text_on_image,
                max_gutter_width,
            );
            if (gutter_width as f64) < min_gutter_width {
                self.bl.clear(boxes);
                self.v[id as usize].percent_score = 0;
            }
        } else {
            self.v[id as usize].percent_score = 0;
        }
    }

    /// `Fit(vertical, force_parallel)`
    pub fn fit(
        &mut self,
        bb: &[BlobNBox],
        id: u32,
        mut vertical: ICoord,
        force_parallel: bool,
    ) -> bool {
        let boxes = self.v[id as usize].boxes;
        self.v[id as usize].needs_refit = false;
        if self.bl.empty(boxes) {
            if !force_parallel {
                return false;
            }
            let t = &mut self.v[id as usize];
            let midpt = ic(t.startpt.x + t.endpt.x, t.startpt.y + t.endpt.y);
            let midpt = ICoord::new(midpt.x / 2, midpt.y / 2);
            t.sort_key = TabVector::sort_key_of(vertical, midpt.x, midpt.y);
            return t.startpt.y != t.endpt.y;
        }
        let items = self.bl.items(boxes);
        let right = self.v[id as usize].is_right_tab();
        let left_tab = self.v[id as usize].is_left_tab();
        if !force_parallel && !self.v[id as usize].is_ragged() {
            let mut linepoints = DetLineFit::default();
            let n = items.len();
            for (i, &b) in items.iter().enumerate() {
                let bx = bb[b as usize].bx;
                let x1 = if right { bx.r } else { bx.l };
                linepoints.add(ICoord::new(x1, bx.b));
                if i == n - 1 {
                    linepoints.add(ICoord::new(x1, bx.t));
                }
            }
            let (_, p1, p2) = linepoints.fit();
            let t = &mut self.v[id as usize];
            t.startpt = p1;
            t.endpt = p2;
            if t.startpt.y != t.endpt.y {
                vertical = ic(t.endpt.x - t.startpt.x, t.endpt.y - t.startpt.y);
            }
        }
        let t = &mut self.v[id as usize];
        let mut start_y = t.startpt.y;
        let mut end_y = t.endpt.y;
        t.sort_key = if left_tab { i32::MAX } else { -i32::MAX };
        t.mean_width = 0;
        let mut width_count = 0;
        let n = items.len();
        for (i, &b) in items.iter().enumerate() {
            let bx = bb[b as usize].bx;
            t.mean_width += bx.width();
            width_count += 1;
            let x1 = if right { bx.r } else { bx.l };
            let bottom_y = bx.b;
            let top_y = bx.t;
            let key = TabVector::sort_key_of(vertical, x1, bottom_y);
            if left_tab == (key < t.sort_key) {
                t.sort_key = key;
                t.startpt = ic(x1, bottom_y);
            }
            let key = TabVector::sort_key_of(vertical, x1, top_y);
            if left_tab == (key < t.sort_key) {
                t.sort_key = key;
                t.startpt = ic(x1, top_y);
            }
            if i == 0 {
                start_y = bottom_y;
            }
            if i == n - 1 {
                end_y = top_y;
            }
        }
        if width_count > 0 {
            t.mean_width = (t.mean_width + width_count - 1) / width_count;
        }
        t.endpt = ic(t.startpt.x + vertical.x, t.startpt.y + vertical.y);
        t.needs_evaluation = true;
        if start_y != end_y {
            t.startpt = ic(
                TabVector::x_at_y_key(vertical, t.sort_key, start_y),
                start_y,
            );
            t.endpt = ic(TabVector::x_at_y_key(vertical, t.sort_key, end_y), end_y);
            return true;
        }
        false
    }

    /// `GetSinglePartner`
    pub fn get_single_partner(&self, id: u32) -> u32 {
        let pl = self.v[id as usize].partners;
        if !self.pl.singleton(pl) {
            return NIL;
        }
        self.pl.first_data(pl)
    }

    /// `VerticalTextlinePartner`
    pub fn vertical_textline_partner(&self, bb: &[BlobNBox], id: u32) -> u32 {
        let pl = self.v[id as usize].partners;
        if !self.pl.singleton(pl) {
            return NIL;
        }
        let partner = self.pl.first_data(pl);
        let b1 = self.bl.items(self.v[id as usize].boxes);
        let b2 = self.bl.items(self.v[partner as usize].boxes);
        let mut num_matched = 0;
        let mut num_unmatched = 0;
        let mut total_widths = 0;
        let mut width = self.v[id as usize].startpt.x - self.v[partner as usize].startpt.x;
        if width < 0 {
            width = -width;
        }
        let mut gaps = Stats::new(0, width * 2 - 1);
        let mut prev_bbox = NIL;
        // box_it2: cycled_list = end of the list reached (one round)
        let mut j = 0usize;
        for &bbox in &b1 {
            let bx = bb[bbox as usize].bx;
            if prev_bbox != NIL {
                gaps.add(bx.b - bb[prev_bbox as usize].bx.t, 1);
            }
            while j < b2.len() && b2[j] != bbox && bb[b2[j] as usize].bx.b < bx.b {
                j += 1;
            }
            if j < b2.len()
                && b2[j] == bbox
                && bb[bbox as usize].region_type >= RegionType::Unknown
                && (prev_bbox == NIL || bb[prev_bbox as usize].region_type >= RegionType::Unknown)
            {
                num_matched += 1;
            } else {
                num_unmatched += 1;
            }
            total_widths += bx.width();
            prev_bbox = bbox;
        }
        if num_unmatched + num_matched == 0 {
            return NIL;
        }
        let avg_width = total_widths as f64 * 1.0 / (num_unmatched + num_matched) as f64;
        let max_gap = self.vertical_gap_fraction * avg_width;
        let min_box_match = ((num_matched + num_unmatched) as f64 * self.vertical_box_ratio) as i32;
        let is_vertical =
            gaps.get_total() > 0 && num_matched >= min_box_match && gaps.median() <= max_gap;
        if is_vertical { partner } else { NIL }
    }

    /// `Print`
    pub fn print(&self, id: u32, prefix: &str) {
        let t = &self.v[id as usize];
        eprintln!(
            "{} {} ({},{})->({},{}) w={} s={}, sort key={}, boxes={}, partners={}",
            prefix,
            K_ALIGNMENT_NAMES[t.alignment as usize],
            t.startpt.x,
            t.startpt.y,
            t.endpt.x,
            t.endpt.y,
            t.mean_width,
            t.percent_score,
            t.sort_key,
            self.bl.length(t.boxes),
            self.pl.length(t.partners)
        );
    }

    /// Vector ids in the list (front to back)
    pub fn ids(&self, list: ListId) -> Vec<u32> {
        self.l.ids(list)
    }
    /// `vectors.add_to_end(v)` (with a new iterator)
    pub fn push_back(&mut self, list: ListId, id: u32) {
        self.l.push_back(list, id);
    }
    /// `vectors.clear()` (the elements are deleted)
    pub fn clear_list(&mut self, list: ListId) {
        for id in self.l.ids(list) {
            self.v[id as usize].deleted = true;
        }
        self.l.clear(list);
    }
}
