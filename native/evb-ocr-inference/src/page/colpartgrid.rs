// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/colpartitiongrid.cpp, src/textord/colpartition.cpp
//   (C) Copyright 2009, Google Inc.
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Port of colpartitiongrid.cpp (ColPartitionGrid: the BBGrid of ColPartitions) and
//! ColPartition::RefinePartners / RefineTextPartnersByMerge (the ones that need the grid).
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::bbgrid::{BBGrid, GridSearch, sort_by_box_left};
use super::blobbox::{
    BND_ABOVE, BND_BELOW, BND_LEFT, BND_RIGHT, BlobNBox, FlowType, Heap, RegionType,
};
use super::colpart::{ColPartition, K_COLUMN_WIDTH_FACTOR, Parts, is_line_type, is_text_type};
use super::colpartset::{Sets, WidthCb, poly_block_from_box};
use super::elist::{CLinks, EIt, ListId, NIL};
use super::geom::{FCoord, ICoord, TBox};
use super::ocr::PolyType;
use super::outline::Bitmap;

const K_MAX_PAD_FACTOR: i32 = 6;
const K_MAX_NEIGHBOUR_DIST_FACTOR: i32 = 4;
const K_MAX_CAPTION_LINES: i32 = 7;
const K_MIN_CAPTION_GAP_RATIO: f64 = 2.0;
const K_MIN_CAPTION_GAP_HEIGHT_RATIO: f64 = 0.5;
const K_MARGIN_OVERLAP_FRACTION: f64 = 0.25;
const K_BIG_PART_SIZE_RATIO: f64 = 1.75;
const K_TINY_ENOUGH_TEXTLINE_OVERLAP_FRACTION: f64 = 0.25;
const K_MAX_PARTITION_SPACING: f64 = 1.75;
const K_SMOOTH_DECISION_MARGIN: i32 = 4;

/// Black pixel count inside a rectangle (Bitmap directly; [`PixIntegral`] for frequent queries).
pub trait PixCount {
    fn pw(&self) -> i32;
    fn ph(&self) -> i32;
    /// number of black pixels in [x0, x1) x [y0, y1) (inside the image, from the top)
    fn count_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize;
    /// `count_rect(..) > 0`
    fn any_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
        self.count_rect(x0, y0, x1, y1) > 0
    }
}
impl PixCount for Bitmap {
    fn pw(&self) -> i32 {
        self.w
    }
    fn ph(&self) -> i32 {
        self.h
    }
    fn count_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
        let mut n = 0usize;
        for py in y0..y1 {
            let row = (py * self.w) as usize;
            n += super::lept::count_nz(&self.data[row + x0 as usize..row + x1 as usize]);
        }
        n
    }
    fn any_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
        (y0..y1).any(|py| {
            let row = (py * self.w) as usize;
            super::lept::first_nz(&self.data[row + x0 as usize..row + x1 as usize]).is_some()
        })
    }
}

/// Summed-area table: O(1) rectangle counting. The table only covers the bounding box of the black pixels
/// (`ox`, `oy`, `bw` x `bh`); queries are clipped to it (no black pixel lies outside).
pub struct PixIntegral {
    w: i32,
    h: i32,
    ox: i32,
    oy: i32,
    bw: i32,
    bh: i32,
    sat: Vec<u32>,
}
thread_local! {
    /// Table buffers of dropped [`PixIntegral`]s (page-sized: reusing them avoids faulting in tens of MB of
    /// fresh memory per table). Emptied by [`PixIntegral::release_buffers`].
    static SAT_POOL: std::cell::RefCell<Vec<Vec<u32>>> = const { std::cell::RefCell::new(Vec::new()) };
}
impl Drop for PixIntegral {
    fn drop(&mut self) {
        let v = std::mem::take(&mut self.sat);
        if v.capacity() >= 1 << 16 {
            let _ = SAT_POOL.try_with(|p| p.borrow_mut().push(v));
        }
    }
}
impl PixIntegral {
    /// Frees the buffers kept for reuse by this thread's dropped tables.
    pub fn release_buffers() {
        let _ = SAT_POOL.try_with(|p| p.borrow_mut().clear());
    }

    /// Table over the black pixels' bounding box (found by a scan first: pays off for sparse images).
    pub fn new(b: &Bitmap) -> PixIntegral {
        let fg = if b.w > 0 && b.h > 0 {
            super::lept::scan_bounds(b, 0, 0, b.w - 1, b.h - 1)
        } else {
            None
        };
        Self::build(b, fg)
    }

    /// [`PixIntegral::new`] for a packed image (the foreground box is unpacked for the build).
    pub fn new_bits(p: &super::pbits::PBits) -> PixIntegral {
        let fg = if p.w > 0 && p.h > 0 {
            p.scan_bounds(0, 0, p.w - 1, p.h - 1)
        } else {
            None
        };
        let Some(fg) = fg else {
            return PixIntegral {
                w: p.w,
                h: p.h,
                ox: 0,
                oy: 0,
                bw: 0,
                bh: 0,
                sat: vec![0],
            };
        };
        let crop = p.crop_bitmap(&fg);
        let mut r = Self::build(&crop, Some(super::lept::LBox::new(0, 0, fg.w, fg.h)));
        (r.w, r.h, r.ox, r.oy) = (p.w, p.h, fg.x, fg.y);
        r
    }

    /// Table over the whole image (for dense images, e.g. a component's own clip).
    pub fn new_full(b: &Bitmap) -> PixIntegral {
        let fg = (b.w > 0 && b.h > 0).then(|| super::lept::LBox::new(0, 0, b.w, b.h));
        Self::build(b, fg)
    }

    fn build(b: &Bitmap, fg: Option<super::lept::LBox>) -> PixIntegral {
        let Some(fg) = fg else {
            return PixIntegral {
                w: b.w,
                h: b.h,
                ox: 0,
                oy: 0,
                bw: 0,
                bh: 0,
                sat: vec![0],
            };
        };
        let (ox, oy, w, h) = (fg.x as usize, fg.y as usize, fg.w as usize, fg.h as usize);
        let stride = b.w as usize;
        let src = |y: usize| &b.data[(oy + y) * stride + ox..(oy + y) * stride + ox + w];
        let n = (w + 1) * (h + 1);
        // a pooled buffer or a fresh one; every entry is written below (no zero fill)
        let pooled = SAT_POOL.try_with(|p| {
            let mut p = p.borrow_mut();
            let i = p.iter().position(|v| v.capacity() >= n)?;
            Some(p.swap_remove(i))
        });
        let mut sat: Vec<u32> = match pooled {
            Ok(Some(mut v)) => {
                v.clear();
                v
            }
            _ => Vec::with_capacity(n),
        };
        let me = |sat| PixIntegral {
            w: b.w,
            h: b.h,
            ox: fg.x,
            oy: fg.y,
            bw: fg.w,
            bh: fg.h,
            sat,
        };
        let s = w + 1;
        sat.extend(std::iter::repeat_n(0u32, s));
        if super::par::threads() <= 1 || h < 256 {
            // single pass: row prefix sum + the row above (one write per entry)
            for y in 0..h {
                let above = y * s;
                sat.push(0);
                let mut rs = 0u32;
                for (x, &v) in src(y).iter().enumerate() {
                    rs += (v != 0) as u32;
                    let p = sat[above + 1 + x];
                    sat.push(p + rs);
                }
            }
            return me(sat);
        }
        // 1) row prefix sums (rows are independent: parallel row blocks; each entry written once)
        super::par::rows_mut(&mut sat.spare_capacity_mut()[..n - s], s, 128, |y0, blk| {
            for (k, cur) in blk.chunks_exact_mut(s).enumerate() {
                let y = y0 + k;
                let mut rs = 0u32;
                cur[0].write(0);
                for (o, &v) in cur[1..].iter_mut().zip(src(y)) {
                    rs += (v != 0) as u32;
                    o.write(rs);
                }
            }
        });
        // SAFETY: the first s entries were pushed; rows_mut handed out every row of the remaining n - s
        // entries exactly once and each entry of each row was written.
        unsafe { sat.set_len(n) };
        // 2) vertical accumulation: columns are independent -> column stripes in parallel (integer sum, order irrelevant)
        let n = super::par::threads().min(s / 256).max(1);
        if n <= 1 {
            for y in 1..h {
                let (prev, cur) = sat[y * s..(y + 2) * s].split_at_mut(s);
                for (o, &p) in cur.iter_mut().zip(prev.iter()) {
                    *o += p;
                }
            }
        } else {
            struct P(*mut u32);
            // SAFETY: each thread only writes/reads its own [c0, c1) column range (disjoint);
            // `sat` is not used anywhere else before the scope ends.
            unsafe impl Send for P {}
            unsafe impl Sync for P {}
            let base = P(sat.as_mut_ptr());
            let per = s.div_ceil(n);
            let base = &base;
            super::par::run(n, |k| {
                let (c0, c1) = ((k * per).min(s), ((k + 1) * per).min(s));
                for y in 1..h {
                    // SAFETY: the [c0, c1) range of rows y and y+1; see above
                    unsafe {
                        let prev = std::slice::from_raw_parts(base.0.add(y * s + c0), c1 - c0);
                        let cur =
                            std::slice::from_raw_parts_mut(base.0.add((y + 1) * s + c0), c1 - c0);
                        for (o, &p) in cur.iter_mut().zip(prev) {
                            *o += p;
                        }
                    }
                }
            });
        }
        me(sat)
    }
}
impl PixCount for PixIntegral {
    fn pw(&self) -> i32 {
        self.w
    }
    fn ph(&self) -> i32 {
        self.h
    }
    fn count_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
        // clip to the table's box (all black pixels are inside it)
        let cx = |x: i32| (x - self.ox).clamp(0, self.bw) as usize;
        let cy = |y: i32| (y - self.oy).clamp(0, self.bh) as usize;
        let (x0, y0, x1, y1) = (cx(x0), cy(y0), cx(x1), cy(y1));
        if x0 >= x1 || y0 >= y1 {
            return 0;
        }
        let s = self.bw as usize + 1;
        (self.sat[y1 * s + x1] + self.sat[y0 * s + x0]
            - self.sat[y0 * s + x1]
            - self.sat[y1 * s + x0]) as usize
    }
}

/// The pixel rectangle [x0, x1) x [y0, y1) of `CountPixelsInRotatedBox` (None: empty).
fn rotated_box_rect<P: PixCount + ?Sized>(
    mut bx: TBox,
    im_box: &TBox,
    rotation: FCoord,
    pix: &P,
) -> Option<(i32, i32, i32, i32)> {
    bx.intersect_with(im_box);
    if bx.null_box() {
        return None;
    }
    bx.rotate(rotation);
    let mut rim = *im_box;
    rim.rotate(rotation);
    let (w, h) = (bx.width(), bx.height());
    let sx = bx.l - rim.l;
    let sy = rim.t - bx.t;
    // rectangle clipped like pixRasterop: outside the source bounds is 0
    let (x0, x1) = (sx.max(0), (sx + w).min(pix.pw()));
    let (y0, y1) = (sy.max(0), (sy + h).min(pix.ph()));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some((x0, y0, x1, y1))
}

/// `ImageFind::CountPixelsInRotatedBox(box, im_box, rotation, pix)`
pub fn count_pixels_in_rotated_box<P: PixCount + ?Sized>(
    bx: TBox,
    im_box: &TBox,
    rotation: FCoord,
    pix: &P,
) -> i32 {
    rotated_box_rect(bx, im_box, rotation, pix)
        .map_or(0, |(x0, y0, x1, y1)| pix.count_rect(x0, y0, x1, y1) as i32)
}

/// `CountPixelsInRotatedBox(box, im_box, rotation, pix) > 0` (stops at the first black pixel).
pub fn any_pixels_in_rotated_box<P: PixCount + ?Sized>(
    bx: TBox,
    im_box: &TBox,
    rotation: FCoord,
    pix: &P,
) -> bool {
    rotated_box_rect(bx, im_box, rotation, pix)
        .is_some_and(|(x0, y0, x1, y1)| pix.any_rect(x0, y0, x1, y1))
}

/// `ImageFind::BlankImageInBetween`
pub fn blank_image_in_between<P: PixCount + ?Sized>(
    box1: &TBox,
    box2: &TBox,
    im_box: &TBox,
    rotation: FCoord,
    pix: &P,
) -> bool {
    let mut search_box = box1.union(box2);
    if box1.x_gap(box2) >= box1.y_gap(box2) {
        if box1.x_gap(box2) <= 0 {
            return true;
        }
        search_box.set_left(box1.r.min(box2.r));
        search_box.set_right(box1.l.max(box2.l));
    } else {
        if box1.y_gap(box2) <= 0 {
            return true;
        }
        search_box.set_top(box1.b.max(box2.b));
        search_box.set_bottom(box1.t.min(box2.t));
    }
    !any_pixels_in_rotated_box(search_box, im_box, rotation, pix)
}

/// Merge box callback (`box_cb`): expands the box to the search box; false = skip
pub type BoxCb<'a> = &'a mut dyn FnMut(&Parts, u32, &mut TBox) -> bool;
/// Merge confirmation (`confirm_cb`)
pub type ConfirmCb<'a> = &'a dyn Fn(&Parts, &[BlobNBox], u32, u32) -> bool;

/// ColPartitionGrid
#[derive(Clone, Debug, Default)]
pub struct PartGrid {
    pub g: BBGrid,
}

/// `OKMergeCandidate(part, candidate, debug)`
fn ok_merge_candidate(ps: &Parts, bb: &[BlobNBox], part: u32, candidate: u32) -> bool {
    if candidate == part {
        return false;
    }
    let (p, c) = (&ps[part], &ps[candidate]);
    if !p.types_match(c) || c.is_unmergeable_type() {
        return false;
    }
    let (pb, cb) = (p.bounding_box, c.bounding_box);
    if c.is_vertical_type() || p.is_vertical_type() {
        let h_dist = -p.h_core_overlap(c);
        if h_dist >= pb.width().max(cb.width()) / 2 {
            return false;
        }
    } else {
        let v_dist = -p.v_core_overlap(c);
        if v_dist >= pb.height().max(cb.height()) / 2 {
            return false;
        }
        if !p.v_significant_core_overlap(c)
            && !ps.ok_diacritic_merge(bb, part, candidate)
            && !ps.ok_diacritic_merge(bb, candidate, part)
        {
            return false;
        }
    }
    true
}

/// `IncreaseInOverlap(merge1, merge2, ok_overlap, parts)`
fn increase_in_overlap(
    ps: &Parts,
    merge1: u32,
    merge2: u32,
    ok_overlap: i32,
    parts: &[u32],
) -> i32 {
    let mut total_area = 0;
    let (m1, m2) = (ps[merge1].bounding_box, ps[merge2].bounding_box);
    let merged_box = m1.union(&m2);
    for &part in parts {
        if part == merge1 || part == merge2 {
            continue;
        }
        let part_box = ps[part].bounding_box;
        let mut overlap_area = part_box.intersection(&merged_box).area();
        if overlap_area > 0 && !ps.ok_merge_overlap(part, merge1, merge2, ok_overlap) {
            total_area += overlap_area;
            overlap_area = part_box.intersection(&m1).area();
            if overlap_area > 0 {
                total_area -= overlap_area;
            }
            let mut intersection_box = part_box.intersection(&m2);
            overlap_area = intersection_box.area();
            if overlap_area > 0 {
                total_area -= overlap_area;
                intersection_box.intersect_with(&m1);
                overlap_area = intersection_box.area();
                if overlap_area > 0 {
                    total_area += overlap_area;
                }
            }
        }
    }
    total_area
}

/// `TestCompatibleCandidates(part, debug, candidates)`
fn test_compatible_candidates(ps: &Parts, bb: &[BlobNBox], part: u32, candidates: &[u32]) -> bool {
    let n = candidates.len();
    for i in 0..n {
        let candidate = candidates[i];
        if !ps.ok_diacritic_merge(bb, candidate, part) {
            // it2(it): the whole list circularly, starting from i
            for k in 0..n {
                let candidate2 = candidates[(i + k) % n];
                if candidate2 != candidate && !ok_merge_candidate(ps, bb, candidate, candidate2) {
                    return false;
                }
            }
        }
    }
    true
}

/// `CLIST::set_subtract(SortByBoxLeft, unique, minuend, subtrahend)` (on sorted vectors)
fn set_subtract(ps: &Parts, minuend: &[u32], subtrahend: &[u32]) -> Vec<u32> {
    let cmp = |a: u32, b: u32| sort_by_box_left(&ps[a].bounding_box, &ps[b].bounding_box);
    let mut cl = CLinks::new();
    let l = cl.new_list();
    let mut si = 0usize;
    for &minu in minuend {
        let mut subtra = NIL;
        if !subtrahend.is_empty() {
            subtra = subtrahend[si];
            while si + 1 < subtrahend.len() && cmp(subtra, minu) < 0 {
                si += 1;
                subtra = subtrahend[si];
            }
        }
        if subtra == NIL || cmp(subtra, minu) != 0 {
            cl.add_sorted(l, cmp, true, minu);
        }
    }
    cl.items(l)
}

/// Sorted (SortByBoxLeft, unique) CLIST insertion — on a Vec
fn add_sorted_vec(ps: &Parts, v: &mut Vec<u32>, id: u32) {
    let cmp = |a: u32, b: u32| sort_by_box_left(&ps[a].bounding_box, &ps[b].bounding_box);
    if v.is_empty() || cmp(*v.last().unwrap(), id) < 0 {
        v.push(id);
        return;
    }
    if *v.last().unwrap() == id {
        return;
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

impl PartGrid {
    pub fn new(gridsize: i32, bleft: ICoord, tright: ICoord) -> PartGrid {
        PartGrid {
            g: BBGrid::new(gridsize, bleft, tright),
        }
    }
    pub fn init(&mut self, gridsize: i32, bleft: ICoord, tright: ICoord) {
        self.g.init(gridsize, bleft, tright);
    }
    pub fn gridsize(&self) -> i32 {
        self.g.gridsize()
    }
    pub fn gridheight(&self) -> i32 {
        self.g.gridheight()
    }
    pub fn gridwidth(&self) -> i32 {
        self.g.gridwidth()
    }
    pub fn bleft(&self) -> ICoord {
        self.g.bleft()
    }
    pub fn tright(&self) -> ICoord {
        self.g.tright()
    }

    pub fn insert(&mut self, ps: &Parts, h_spread: bool, v_spread: bool, p: u32) {
        self.g
            .insert_bbox(h_spread, v_spread, p, &|i| ps[i].bounding_box);
    }
    pub fn remove(&mut self, ps: &Parts, p: u32) {
        self.g.remove_bbox(p, &|i| ps[i].bounding_box);
    }
    /// All partitions via a full search (in order)
    pub fn all_parts(&self, ps: &Parts) -> Vec<u32> {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        let mut v = Vec::new();
        loop {
            let p = gs.next_full_search(&self.g, &|i| ps[i].bounding_box);
            if p == NIL {
                break;
            }
            v.push(p);
        }
        v
    }
    pub fn next_full(&self, gs: &mut GridSearch, ps: &Parts) -> u32 {
        gs.next_full_search(&self.g, &|i| ps[i].bounding_box)
    }
    pub fn next_rect(&self, gs: &mut GridSearch, ps: &Parts) -> u32 {
        gs.next_rect_search(&self.g, &|i| ps[i].bounding_box)
    }
    pub fn gs_remove(&mut self, gs: &mut GridSearch, ps: &Parts) {
        gs.remove_bbox(&mut self.g, &|i| ps[i].bounding_box);
    }

    /// `Merges(box_cb, confirm_cb)`
    pub fn merges(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        box_cb: BoxCb,
        confirm_cb: Option<ConfirmCb>,
    ) {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if self.merge_part(ps, bb, box_cb, confirm_cb, part) {
                gs.reposition_iterator(&self.g);
            }
        }
    }

    /// `MergePart(box_cb, confirm_cb, part)`
    pub fn merge_part(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        box_cb: BoxCb,
        confirm_cb: Option<ConfirmCb>,
        part: u32,
    ) -> bool {
        if ps[part].is_unmergeable_type() {
            return false;
        }
        let mut any_done = false;
        loop {
            let mut merge_done = false;
            let mut bx = ps[part].bounding_box;
            if box_cb(ps, part, &mut bx) {
                let merge_candidates = self.find_merge_candidates(ps, bb, part, &bx);
                let (neighbour, overlap_increase) =
                    self.best_merge_candidate(ps, bb, part, &merge_candidates, confirm_cb);
                if neighbour != NIL && overlap_increase <= 0 {
                    self.remove(ps, neighbour);
                    self.remove(ps, part);
                    ps.absorb(bb, part, neighbour, None);
                    self.insert(ps, true, true, part);
                    merge_done = true;
                    any_done = true;
                }
            }
            if !merge_done {
                break;
            }
        }
        any_done
    }

    /// `ComputeTotalOverlap(nullptr)`
    pub fn compute_total_overlap(&self, ps: &Parts) -> i32 {
        let mut total_overlap = 0;
        for part in self.all_parts(ps) {
            let part_box = ps[part].bounding_box;
            let neighbors = self.find_overlapping_partitions(ps, &part_box, part);
            for n in neighbors {
                total_overlap += ps[n].bounding_box.intersection(&part_box).area();
            }
        }
        total_overlap
    }

    /// `FindOverlappingPartitions(box, not_this, parts)` (sorted by SortByBoxLeft)
    pub fn find_overlapping_partitions(&self, ps: &Parts, bx: &TBox, not_this: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut rs = GridSearch::new();
        rs.start_rect_search(&self.g, bx);
        loop {
            let part = self.next_rect(&mut rs, ps);
            if part == NIL {
                break;
            }
            if part != not_this {
                add_sorted_vec(ps, &mut out, part);
            }
        }
        out
    }

    /// `BestMergeCandidate(part, candidates, debug, confirm_cb, &overlap_increase)`
    pub fn best_merge_candidate(
        &self,
        ps: &Parts,
        bb: &[BlobNBox],
        part: u32,
        candidates: &[u32],
        confirm_cb: Option<ConfirmCb>,
    ) -> (u32, i32) {
        if candidates.is_empty() {
            return (NIL, 0);
        }
        let ok_overlap =
            (K_TINY_ENOUGH_TEXTLINE_OVERLAP_FRACTION * self.gridsize() as f64 + 0.5) as i32;
        let part_box = ps[part].bounding_box;
        let mut best_candidate = NIL;
        let mut full_box = part_box;
        for &c in candidates {
            full_box.add(&ps[c].bounding_box);
        }
        let neighbours = self.find_overlapping_partitions(ps, &full_box, part);
        let non_candidate_neighbours = set_subtract(ps, &neighbours, candidates);
        let mut worst_nc_increase = 0;
        let mut best_increase = i32::MAX;
        let mut best_area = 0;
        for &candidate in candidates {
            if let Some(cf) = confirm_cb
                && !cf(ps, bb, part, candidate)
            {
                continue;
            }
            let mut increase = increase_in_overlap(ps, part, candidate, ok_overlap, &neighbours);
            let cand_box = ps[candidate].bounding_box;
            if best_candidate == NIL || increase < best_increase {
                best_candidate = candidate;
                best_increase = increase;
                best_area = cand_box.bounding_union(&part_box).area() - cand_box.area();
            } else if increase == best_increase {
                let area = cand_box.bounding_union(&part_box).area() - cand_box.area();
                if area < best_area {
                    best_area = area;
                    best_candidate = candidate;
                }
            }
            increase =
                increase_in_overlap(ps, part, candidate, ok_overlap, &non_candidate_neighbours);
            if increase > worst_nc_increase {
                worst_nc_increase = increase;
            }
        }
        if best_increase > 0
            && worst_nc_increase < best_increase
            && test_compatible_candidates(ps, bb, part, candidates)
        {
            best_increase = worst_nc_increase;
        }
        (best_candidate, best_increase)
    }

    /// `SplitOverlappingPartitions(big_parts)`
    pub fn split_overlapping_partitions(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        big_parts: ListId,
    ) {
        let ok_overlap =
            (K_TINY_ENOUGH_TEXTLINE_OVERLAP_FRACTION * self.gridsize() as f64 + 0.5) as i32;
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            let bx = ps[part].bounding_box;
            let mut rs = GridSearch::new();
            rs.set_unique_mode(true);
            rs.start_rect_search(&self.g, &bx);
            let mut unresolved_overlaps = 0;
            loop {
                let neighbour = self.next_rect(&mut rs, ps);
                if neighbour == NIL {
                    break;
                }
                if neighbour == part {
                    continue;
                }
                let neighbour_box = ps[neighbour].bounding_box;
                if ps.ok_merge_overlap(neighbour, part, part, ok_overlap)
                    && ps.ok_merge_overlap(part, neighbour, neighbour, ok_overlap)
                {
                    continue;
                }
                if !ps.is_singleton(part) {
                    let excluded = ps.biggest_box(bb, part);
                    let shrunken = ps.bounds_without_box(bb, part, excluded);
                    if !shrunken.overlap(&neighbour_box)
                        && bb[excluded as usize].bx.height() as f64
                            > K_BIG_PART_SIZE_RATIO * shrunken.height() as f64
                    {
                        self.gs_remove(&mut gs, ps);
                        ps.remove_box(bb, part, excluded);
                        ps.make_big_partition(bb, excluded, Some(big_parts));
                        self.insert(ps, true, true, part);
                        gs.reposition_iterator(&self.g);
                        break;
                    }
                } else if bx.contains(&neighbour_box) {
                    unresolved_overlaps += 1;
                    continue;
                }
                if !ps.is_singleton(neighbour) {
                    let excluded = ps.biggest_box(bb, neighbour);
                    let shrunken = ps.bounds_without_box(bb, neighbour, excluded);
                    if !shrunken.overlap(&bx)
                        && bb[excluded as usize].bx.height() as f64
                            > K_BIG_PART_SIZE_RATIO * shrunken.height() as f64
                    {
                        self.gs_remove(&mut rs, ps);
                        ps.remove_box(bb, neighbour, excluded);
                        ps.make_big_partition(bb, excluded, Some(big_parts));
                        self.insert(ps, true, true, neighbour);
                        gs.reposition_iterator(&self.g);
                        break;
                    }
                }
                let part_overlap_count = ps.count_overlapping_boxes(bb, part, &neighbour_box);
                let neighbour_overlap_count = ps.count_overlapping_boxes(bb, neighbour, &bx);
                let mut right_part = NIL;
                if neighbour_overlap_count <= part_overlap_count || ps.is_singleton(part) {
                    let split_blob = ps.overlap_split_blob(bb, neighbour, &bx);
                    if split_blob != NIL {
                        self.gs_remove(&mut rs, ps);
                        right_part = ps.split_at_blob(bb, neighbour, split_blob);
                        self.insert(ps, true, true, neighbour);
                        assert!(right_part != NIL);
                    }
                } else {
                    let split_blob = ps.overlap_split_blob(bb, part, &neighbour_box);
                    if split_blob != NIL {
                        self.gs_remove(&mut gs, ps);
                        right_part = ps.split_at_blob(bb, part, split_blob);
                        self.insert(ps, true, true, part);
                        assert!(right_part != NIL);
                    }
                }
                if right_part != NIL {
                    self.insert(ps, true, true, right_part);
                    gs.reposition_iterator(&self.g);
                    rs.reposition_iterator(&self.g);
                    break;
                }
            }
            if unresolved_overlaps > 2 && ps.is_singleton(part) {
                self.remove(ps, part);
                ps[part].block_owned = true;
                ps.l.push_back(big_parts, part);
                gs.reposition_iterator(&self.g);
            }
        }
    }

    /// `GridSmoothNeighbours(source_type, nontext_map, im_box, rerotation)`
    pub fn grid_smooth_neighbours(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        source_type: FlowType,
        nontext_map: &PixIntegral,
        im_box: &TBox,
        rotation: FCoord,
    ) -> bool {
        // The sweep visits the parts in grid order; a part's decision reads its own type/flow (changed only
        // by its own step) and the types/flows of the neighbours its searches return. All decisions are
        // computed in parallel on the starting state; in the ordered pass a decision is recomputed if one
        // of those neighbours already changed in this sweep (identical to the sequential sweep).
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        let mut cands = Vec::new();
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if ps[part].flow != source_type || is_line_type(ps[part].blob_type) {
                continue;
            }
            cands.push(part);
        }
        let (psr, bbr): (&Parts, &[BlobNBox]) = (ps, bb);
        let pre = super::par::map(&cands, 32, |&part| {
            let mut reads = Vec::new();
            let d = self.smooth_decision(psr, bbr, nontext_map, im_box, rotation, part, &mut reads);
            (d, reads)
        });
        let mut changed = super::bbgrid::IdSet::default();
        let mut any_changed = false;
        for (&part, (d, reads)) in cands.iter().zip(pre) {
            let d = if !changed.is_empty() && reads.iter().any(|r| changed.contains(r)) {
                self.smooth_decision(ps, bb, nontext_map, im_box, rotation, part, &mut Vec::new())
            } else {
                d
            };
            if let Some((flow, blob_type)) = d {
                ps[part].flow = flow;
                ps[part].blob_type = blob_type;
                ps.set_blob_types(bb, part);
                changed.insert(part);
                any_changed = true;
            }
        }
        any_changed
    }

    /// `ReflectInYAxis`
    pub fn reflect_in_y_axis(&mut self, ps: &mut Parts, bb: &[BlobNBox]) {
        let parts = self.all_parts(ps);
        let bot_left = ICoord::new(-self.tright().x, self.bleft().y);
        let top_right = ICoord::new(-self.bleft().x, self.tright().y);
        let gs = self.gridsize();
        self.init(gs, bot_left, top_right);
        for p in parts {
            ps.reflect_in_y_axis(bb, p);
            self.insert(ps, true, true, p);
        }
    }

    /// `ExtractPartitionsAsBlocks(blocks, to_blocks)`
    pub fn extract_partitions_as_blocks(
        &mut self,
        ps: &mut Parts,
        h: &mut Heap,
        blocks: ListId,
        to_blocks: ListId,
    ) {
        for part in self.all_parts(ps) {
            let blob_type = ps[part].blob_type;
            if is_text_type(blob_type)
                || (blob_type == RegionType::Unknown && ps.boxes_count(part) > 1)
            {
                let kind = if blob_type == RegionType::VertText {
                    PolyType::VerticalText
                } else {
                    PolyType::FlowingText
                };
                let bx = ps[part].bounding_box;
                let median_width = ps[part].median_width;
                let median_height = ps[part].median_height;
                let row = ps.make_to_row(h, part);
                if row == NIL {
                    ps.delete_boxes(&mut h.bb, part);
                    continue;
                }
                let block = h.new_block(bx);
                h.ocr.blocks[block as usize].poly = Some(poly_block_from_box(&bx, kind));
                let to_block = h.new_to_block(block);
                let rows = h.to_blocks[to_block as usize].rows;
                h.rowl.push_back(rows, row);
                let tb = &mut h.to_blocks[to_block as usize];
                if blob_type == RegionType::VertText {
                    tb.line_size = median_width as f32;
                    tb.line_spacing = bx.width() as f32;
                    tb.max_blob_size = (bx.width() + 1) as f32;
                } else {
                    tb.line_size = median_height as f32;
                    tb.line_spacing = bx.height() as f32;
                    tb.max_blob_size = (bx.height() + 1) as f32;
                }
                if tb.line_size == 0.0 {
                    tb.line_size = 1.0;
                }
                h.ocr.blockl.push_back(blocks, block);
                h.tbl.push_back(to_blocks, to_block);
            } else {
                ps.delete_boxes(&mut h.bb, part);
            }
        }
        self.g.clear();
    }

    /// `Deskew(deskew)`
    pub fn deskew(&mut self, ps: &mut Parts, bb: &[BlobNBox], deskew: FCoord) {
        let parts = self.all_parts(ps);
        let mut grid_box = TBox::from_pts(self.bleft(), self.tright());
        grid_box.rotate_large(deskew);
        let gs = self.gridsize();
        self.init(gs, grid_box.botleft(), grid_box.topright());
        for p in parts {
            ps.compute_limits(bb, p);
            self.insert(ps, true, true, p);
        }
    }

    /// `MakeColPartSets(part_sets)`: one set per row (NIL = none); false if there is no partition at all
    pub fn make_col_part_sets(
        &self,
        ps: &mut Parts,
        sets: &mut Sets,
        part_sets: &mut Vec<u32>,
    ) -> bool {
        let gh = self.gridheight();
        let lists: Vec<ListId> = (0..gh).map(|_| ps.new_list()).collect();
        let mut any = false;
        for part in self.all_parts(ps) {
            let bt = ps[part].blob_type;
            if bt != RegionType::Noise && (bt != RegionType::Unknown || !ps.is_singleton(part)) {
                let pb = ps[part].bounding_box;
                let (_, gy) = self.g.grid_coords(pb.l, pb.b);
                ps.l.push_back(lists[gy as usize], part);
                any = true;
            }
        }
        if any {
            for l in lists {
                let s = if !ps.l.empty(l) {
                    sets.new_from_list(ps, l)
                } else {
                    NIL
                };
                part_sets.push(s);
            }
        }
        any
    }

    /// `MakeSingleColumnSet(cb)`
    pub fn make_single_column_set(&self, ps: &mut Parts, sets: &mut Sets, cb: WidthCb) -> u32 {
        let mut single = NIL;
        for part in self.all_parts(ps) {
            let bt = ps[part].blob_type;
            if bt != RegionType::Noise && (bt != RegionType::Unknown || !ps.is_singleton(part)) {
                let flow = ps[part].flow;
                if (bt == RegionType::Text
                    && matches!(
                        flow,
                        FlowType::StrongChain
                            | FlowType::Chain
                            | FlowType::Leader
                            | FlowType::TextOnImage
                    ))
                    || bt == RegionType::RectImage
                    || bt == RegionType::PolyImage
                {
                    if single == NIL {
                        single = ps.shallow_copy(part);
                        ps[single].blob_type = RegionType::Text;
                        let src = ps[single].clone();
                        ps[single].copy_left_tab(&src, false);
                        let src = ps[single].clone();
                        ps[single].copy_right_tab(&src, false);
                    } else {
                        if ps[part].left_key < ps[single].left_key {
                            let src = ps[part].clone();
                            ps[single].copy_left_tab(&src, false);
                        }
                        if ps[part].right_key > ps[single].right_key {
                            let src = ps[part].clone();
                            ps[single].copy_right_tab(&src, false);
                        }
                    }
                }
            }
        }
        if single != NIL {
            ps.set_column_goodness(single, cb);
            return sets.new_from_part(ps, single);
        }
        NIL
    }

    /// `ClaimBoxes`
    pub fn claim_boxes(&self, ps: &Parts, bb: &mut [BlobNBox]) {
        for p in self.all_parts(ps) {
            ps.claim_boxes(bb, p);
        }
    }

    /// `ReTypeBlobs(im_blobs)`: image blobs are added to the `im_blobs` list
    pub fn retype_blobs(&mut self, ps: &mut Parts, h: &mut Heap, im_blobs: ListId) {
        let mut im_it = EIt::new(&h.bbl, im_blobs);
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            let blob_type = ps[part].blob_type;
            let flow = ps[part].flow;
            let mut any_blobs_moved = false;
            if blob_type == RegionType::PolyImage || blob_type == RegionType::RectImage {
                for b in ps.boxes(part) {
                    im_it.add_after_then_move(&mut h.bbl, b);
                }
            } else if blob_type != RegionType::Noise {
                let bl = ps[part].boxes;
                let mut it = ps.cl.it(bl);
                it.mark_cycle_pt();
                while !it.cycled_list(&ps.cl.l) {
                    let b = ps.cl.it_data(&it);
                    if h.bb[b as usize].region_type == RegionType::Noise {
                        h.bb[b as usize].owner = NIL;
                        ps.cl.extract(&mut it);
                        any_blobs_moved = true;
                    } else {
                        h.bb[b as usize].region_type = blob_type;
                        if h.bb[b as usize].flow != FlowType::Leader {
                            h.bb[b as usize].flow = flow;
                        }
                    }
                    it.forward(&ps.cl.l);
                }
            }
            if blob_type == RegionType::Noise || ps.is_empty(part) {
                ps.disown_boxes(&mut h.bb, part);
                // to the dead_parts list (deleted on return)
                self.gs_remove(&mut gs, ps);
                ps.delete_part(part);
            } else if any_blobs_moved {
                self.gs_remove(&mut gs, ps);
                ps.compute_limits(&h.bb, part);
                self.insert(ps, true, true, part);
                gs.reposition_iterator(&self.g);
            }
        }
    }

    /// `RecomputeBounds(gridsize, bleft, tright, vertical)`
    pub fn recompute_bounds(
        &mut self,
        ps: &mut Parts,
        bb: &[BlobNBox],
        gridsize: i32,
        bleft: ICoord,
        tright: ICoord,
        vertical: ICoord,
    ) {
        let parts = self.all_parts(ps);
        self.init(gridsize, bleft, tright);
        for p in parts {
            ps[p].vertical = vertical;
            ps.compute_limits(bb, p);
            self.insert(ps, true, true, p);
        }
    }

    /// `GridFindMargins(best_columns)`
    pub fn grid_find_margins(&self, ps: &mut Parts, sets: &Sets, best_columns: Option<&[u32]>) {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        let mut todo = Vec::new();
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            let columns = best_columns.map_or(NIL, |bc| bc[gs.grid_y() as usize]);
            todo.push((part, columns));
        }
        // FindPartitionMargins reads boxes and columns and writes only the part's margins: computed in
        // parallel, written in grid order (same result)
        let psr: &Parts = ps;
        let margins = super::par::map(&todo, 64, |&(part, columns)| {
            self.partition_margins(psr, sets, columns, part)
        });
        for (&(part, _), (l, r)) in todo.iter().zip(margins) {
            ps[part].left_margin = l;
            ps[part].right_margin = r;
        }
    }

    /// `ListFindMargins(best_columns, parts)`
    pub fn list_find_margins(
        &self,
        ps: &mut Parts,
        sets: &Sets,
        best_columns: Option<&[u32]>,
        parts: ListId,
    ) {
        for part in ps.l.ids(parts) {
            let mut columns = NIL;
            if let Some(bc) = best_columns {
                let pb = ps[part].bounding_box;
                let (_, gy) = self.g.grid_coords(pb.l, pb.b);
                columns = bc[gy as usize];
            }
            self.find_partition_margins(ps, sets, columns, part);
        }
    }

    /// `DeleteParts`
    pub fn delete_parts(&mut self, ps: &mut Parts, bb: &mut [BlobNBox]) {
        for p in self.all_parts(ps) {
            ps.disown_boxes(bb, p);
            ps.delete_part(p);
        }
        self.g.clear();
    }

    /// `DeleteUnknownParts(block)`
    pub fn delete_unknown_parts(&mut self, ps: &mut Parts, h: &mut Heap, tb: u32) {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if ps[part].blob_type == RegionType::Unknown {
                self.gs_remove(&mut gs, ps);
                ps[part].flow = FlowType::NonText;
                ps[part].blob_type = RegionType::Noise;
                ps.set_blob_types(&mut h.bb, part);
                ps.disown_boxes(&mut h.bb, part);
                ps.delete_part(part);
            }
        }
        h.to_block_delete_unowned_noise(tb);
    }

    /// `DeleteNonLeaderParts`
    pub fn delete_non_leader_parts(&mut self, ps: &mut Parts, bb: &mut [BlobNBox]) {
        let mut gs = GridSearch::new();
        gs.start_full_search(&self.g);
        loop {
            let part = self.next_full(&mut gs, ps);
            if part == NIL {
                break;
            }
            if ps[part].flow != FlowType::Leader {
                self.gs_remove(&mut gs, ps);
                if ps.release_non_leader_boxes(bb, part) {
                    self.insert(ps, true, true, part);
                    gs.reposition_iterator(&self.g);
                } else {
                    ps.delete_part(part);
                }
            }
        }
    }

    /// `FindFigureCaptions`
    pub fn find_figure_captions(&self, ps: &mut Parts, bb: &mut [BlobNBox]) {
        for part in self.all_parts(ps) {
            if !ps[part].is_image_type() {
                continue;
            }
            let part_box = ps[part].bounding_box;
            let mut best_caption = NIL;
            let mut best_dist = 0;
            let mut best_upper = false;
            for upper in [false, true] {
                let partners = ps.partner_ids(part, upper);
                // if there is an image partner this direction is skipped (if the loop did not complete)
                if partners.iter().any(|&q| ps[q].is_image_type()) {
                    continue;
                }
                for &partner in &partners {
                    if !ps[partner].is_text_type() || ps[partner].type_ == PolyType::Table {
                        continue;
                    }
                    let partner_box = ps[partner].bounding_box;
                    if partner_box.l >= part_box.l && partner_box.r <= part_box.r {
                        let dist = partner_box.y_gap(&part_box);
                        if best_caption == NIL || dist < best_dist {
                            best_dist = dist;
                            best_caption = partner;
                            best_upper = upper;
                        }
                    }
                }
            }
            if best_caption != NIL {
                let mut line_count = 0;
                let mut biggest_gap = 0;
                let mut smallest_gap = i16::MAX as i32;
                let mut total_height = 0;
                let mut mean_height = 0;
                let mut end_partner = NIL;
                let mut next_partner = NIL;
                let mut partner = best_caption;
                while partner != NIL && line_count <= K_MAX_CAPTION_LINES {
                    if !ps[partner].is_text_type() {
                        end_partner = partner;
                        break;
                    }
                    line_count += 1;
                    total_height += ps[partner].bounding_box.height();
                    next_partner = ps.singleton_partner(partner, best_upper);
                    if next_partner != NIL {
                        let gap = ps[partner]
                            .bounding_box
                            .y_gap(&ps[next_partner].bounding_box);
                        if gap > biggest_gap {
                            biggest_gap = gap;
                            end_partner = next_partner;
                            mean_height = total_height / line_count;
                        } else if gap < smallest_gap {
                            smallest_gap = gap;
                        }
                        if biggest_gap as f64 > mean_height as f64 * K_MIN_CAPTION_GAP_HEIGHT_RATIO
                            && biggest_gap as f64 > smallest_gap as f64 * K_MIN_CAPTION_GAP_RATIO
                        {
                            break;
                        }
                    }
                    partner = next_partner;
                }
                if next_partner == NIL && line_count <= K_MAX_CAPTION_LINES {
                    end_partner = NIL;
                }
                if line_count <= K_MAX_CAPTION_LINES {
                    let mut partner = best_caption;
                    while partner != NIL && partner != end_partner {
                        ps[partner].type_ = PolyType::CaptionText;
                        ps.set_blob_types(bb, partner);
                        partner = ps.singleton_partner(partner, best_upper);
                    }
                }
            }
        }
    }

    /// `FindPartitionPartners()`
    pub fn find_partition_partners_all(&self, ps: &mut Parts) {
        // the partner searches read boxes, medians, types and margins, not the partner lists: all are
        // computed in parallel, the partners are added in the original order (same lists)
        let parts = self.all_parts(ps);
        let psr: &Parts = ps;
        let found = super::par::map(&parts, 64, |&part| {
            if psr[part].is_vertical_type() {
                [
                    self.v_partition_partner(psr, true, part),
                    self.v_partition_partner(psr, false, part),
                ]
            } else {
                [
                    self.partition_partner(psr, true, part),
                    self.partition_partner(psr, false, part),
                ]
            }
        });
        for (&part, f) in parts.iter().zip(found) {
            for (dir, best) in [true, false].into_iter().zip(f) {
                if best != NIL {
                    ps.add_partner(part, dir, best);
                }
            }
        }
    }

    /// `FindPartitionPartners(upper, part)`
    pub fn find_partition_partners(&self, ps: &mut Parts, upper: bool, part: u32) {
        let best = self.partition_partner(ps, upper, part);
        if best != NIL {
            ps.add_partner(part, upper, best);
        }
    }

    /// The partner `FindPartitionPartners(upper, part)` adds (NIL: none).
    fn partition_partner(&self, ps: &Parts, upper: bool, part: u32) -> u32 {
        if ps[part].type_ == PolyType::Noise {
            return NIL;
        }
        let bx = ps[part].bounding_box;
        let top = ps[part].median_top;
        let bottom = ps[part].median_bottom;
        let height = top - bottom;
        let mid_y = (bottom + top) / 2;
        let mut vs = GridSearch::new();
        vs.start_vertical_search(&self.g, bx.l, bx.r, ps[part].mid_y());
        let mut best_neighbour = NIL;
        let mut best_dist = i32::MAX;
        loop {
            let neighbour = vs.next_vertical_search(&self.g, !upper);
            if neighbour == NIL {
                break;
            }
            if neighbour == part || ps[neighbour].type_ == PolyType::Noise {
                continue;
            }
            let nb = ps[neighbour].median_bottom;
            let nt = ps[neighbour].median_top;
            let neighbour_y = (nb + nt) / 2;
            if upper != (neighbour_y > mid_y) {
                continue;
            }
            if !ps[part].h_overlaps(&ps[neighbour]) && !ps[part].within_same_margins(&ps[neighbour])
            {
                continue;
            }
            if !ps[part].types_match(&ps[neighbour]) {
                if best_neighbour == NIL {
                    best_neighbour = neighbour;
                }
                continue;
            }
            let dist = if upper { nb - top } else { bottom - nt };
            if dist as f64 <= K_MAX_PARTITION_SPACING * height as f64 {
                if dist < best_dist {
                    best_dist = dist;
                    best_neighbour = neighbour;
                }
            } else {
                break;
            }
        }
        best_neighbour
    }

    /// `FindVPartitionPartners(to_the_left, part)`
    pub fn find_v_partition_partners(&self, ps: &mut Parts, to_the_left: bool, part: u32) {
        let best = self.v_partition_partner(ps, to_the_left, part);
        if best != NIL {
            ps.add_partner(part, to_the_left, best);
        }
    }

    /// The partner `FindVPartitionPartners(to_the_left, part)` adds (NIL: none).
    fn v_partition_partner(&self, ps: &Parts, to_the_left: bool, part: u32) -> u32 {
        if ps[part].type_ == PolyType::Noise {
            return NIL;
        }
        let bx = ps[part].bounding_box;
        let left = ps[part].median_left;
        let right = ps[part].median_right;
        let width = if right >= left { right - left } else { -1 };
        let mid_x = (left + right) / 2;
        let mut hs = GridSearch::new();
        hs.start_side_search(&self.g, mid_x, bx.b, bx.t);
        let mut best_neighbour = NIL;
        let mut best_dist = i32::MAX;
        loop {
            let neighbour = hs.next_side_search(&self.g, to_the_left);
            if neighbour == NIL {
                break;
            }
            if neighbour == part || ps[neighbour].type_ == PolyType::Noise {
                continue;
            }
            let nl = ps[neighbour].median_left;
            let nr = ps[neighbour].median_right;
            let neighbour_x = (nl + nr) / 2;
            if to_the_left != (neighbour_x < mid_x) {
                continue;
            }
            if !ps[part].v_overlaps(&ps[neighbour]) {
                continue;
            }
            if !ps[part].types_match(&ps[neighbour]) {
                continue;
            }
            let dist = if to_the_left { left - nr } else { nl - right };
            if dist as f64 <= K_MAX_PARTITION_SPACING * width as f64 {
                if dist < best_dist || best_neighbour == NIL {
                    best_dist = dist;
                    best_neighbour = neighbour;
                }
            } else {
                break;
            }
        }
        best_neighbour
    }

    /// `RefinePartitionPartners(get_desperate)`
    pub fn refine_partition_partners(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        get_desperate: bool,
    ) {
        let mut gs = GridSearch::new();
        // PT_UNKNOWN + 1 .. PT_COUNT (dahil); PT_COUNT = 15
        for t in 1..=15 {
            gs.start_full_search(&self.g);
            loop {
                let part = self.next_full(&mut gs, ps);
                if part == NIL {
                    break;
                }
                self.refine_partners(ps, bb, part, t, get_desperate);
                gs.reposition_iterator(&self.g);
            }
        }
    }

    /// `ColPartition::RefinePartners(type, get_desperate, grid)` (`t` = PolyBlockType count; 15 = PT_COUNT)
    pub fn refine_partners(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        part: u32,
        t: i32,
        get_desperate: bool,
    ) {
        let my = ps[part].type_ as i32;
        let similar = my == t
            || (my == PolyType::FlowingText as i32 && t == PolyType::InlineEquation as i32)
            || (t == PolyType::FlowingText as i32 && my == PolyType::InlineEquation as i32);
        if similar {
            self.refine_partners_internal(ps, bb, part, true, get_desperate);
            self.refine_partners_internal(ps, bb, part, false, get_desperate);
        } else if t == 15 {
            ps.refine_partners_by_type(part, true);
            ps.refine_partners_by_type(part, false);
            let ul = ps.partners(part, true);
            if !ps.cl.empty(ul) && !ps.cl.singleton(ul) {
                ps.refine_partners_by_overlap(part, true);
            }
            let ll = ps.partners(part, false);
            if !ps.cl.empty(ll) && !ps.cl.singleton(ll) {
                ps.refine_partners_by_overlap(part, false);
            }
        }
    }

    /// `ColPartition::RefinePartnersInternal`
    fn refine_partners_internal(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        part: u32,
        upper: bool,
        get_desperate: bool,
    ) {
        let l = ps.partners(part, upper);
        let multi = |ps: &Parts| !ps.cl.empty(l) && !ps.cl.singleton(l);
        if multi(ps) {
            ps.refine_partners_by_type(part, upper);
            if multi(ps) {
                ps.refine_partner_shortcuts(part, upper);
                if multi(ps) {
                    if ColPartition::types_similar(ps[part].type_, PolyType::FlowingText)
                        && get_desperate
                    {
                        self.refine_text_partners_by_merge(ps, bb, part, upper, false);
                        if multi(ps) {
                            self.refine_text_partners_by_merge(ps, bb, part, upper, true);
                        }
                    }
                    if multi(ps) {
                        ps.refine_partners_by_overlap(part, upper);
                    }
                }
            }
        }
    }

    /// `ColPartition::RefineTextPartnersByMerge`
    fn refine_text_partners_by_merge(
        &mut self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        part: u32,
        upper: bool,
        desperate: bool,
    ) {
        let l = ps.partners(part, upper);
        while !ps.cl.empty(l) && !ps.cl.singleton(l) {
            let ids = ps.cl.items(l);
            let p0 = ids[0];
            let mut candidates = Vec::new();
            for &c in &ids[1..] {
                if ps[p0].first_column == ps[c].last_column
                    && ps[p0].last_column == ps[c].first_column
                {
                    candidates.push(c);
                }
            }
            let (candidate, overlap_increase) =
                self.best_merge_candidate(ps, bb, p0, &candidates, None);
            if candidate != NIL && (overlap_increase <= 0 || desperate) {
                self.remove(ps, candidate);
                self.remove(ps, p0);
                ps.absorb(bb, p0, candidate, None);
                self.insert(ps, true, true, p0);
                if overlap_increase > 0 {
                    ps[p0].desperately_merged = true;
                }
            } else {
                break;
            }
        }
    }

    /// `FindMergeCandidates(part, search_box, debug, candidates)`
    fn find_merge_candidates(
        &self,
        ps: &Parts,
        bb: &[BlobNBox],
        part: u32,
        search_box: &TBox,
    ) -> Vec<u32> {
        let ok_overlap =
            (K_TINY_ENOUGH_TEXTLINE_OVERLAP_FRACTION * self.gridsize() as f64 + 0.5) as i32;
        let part_box = ps[part].bounding_box;
        let mut out = Vec::new();
        let mut rs = GridSearch::new();
        rs.set_unique_mode(true);
        rs.start_rect_search(&self.g, search_box);
        loop {
            let candidate = self.next_rect(&mut rs, ps);
            if candidate == NIL {
                break;
            }
            if !ok_merge_candidate(ps, bb, part, candidate) {
                continue;
            }
            let c_box = ps[candidate].bounding_box;
            if !part_box.contains(&c_box) && !c_box.contains(&part_box) {
                let merged_box = part_box.union(&c_box);
                let mut ms = GridSearch::new();
                ms.set_unique_mode(true);
                ms.start_rect_search(&self.g, &merged_box);
                let mut neighbour;
                loop {
                    neighbour = self.next_rect(&mut ms, ps);
                    if neighbour == NIL {
                        break;
                    }
                    if neighbour == part || neighbour == candidate {
                        continue;
                    }
                    if ps.ok_merge_overlap(neighbour, part, candidate, ok_overlap) {
                        continue;
                    }
                    let n_box = ps[neighbour].bounding_box;
                    if !n_box.overlap(&part_box)
                        && !n_box.overlap(&c_box)
                        && !ok_merge_candidate(ps, bb, part, neighbour)
                        && !ok_merge_candidate(ps, bb, candidate, neighbour)
                    {
                        break;
                    }
                }
                if neighbour != NIL {
                    continue;
                }
            }
            add_sorted_vec(ps, &mut out, candidate);
        }
        out
    }

    /// `SmoothRegionType(nontext_map, im_box, rerotation, debug, part)`
    fn smooth_region_type(
        &self,
        ps: &mut Parts,
        bb: &mut [BlobNBox],
        nontext_map: &PixIntegral,
        im_box: &TBox,
        rerotation: FCoord,
        part: u32,
    ) -> bool {
        match self.smooth_decision(
            ps,
            bb,
            nontext_map,
            im_box,
            rerotation,
            part,
            &mut Vec::new(),
        ) {
            Some((flow, blob_type)) => {
                ps[part].flow = flow;
                ps[part].blob_type = blob_type;
                ps.set_blob_types(bb, part);
                true
            }
            None => false,
        }
    }

    /// The reading part of `SmoothRegionType`: the new (flow, blob type) if they change. The partitions
    /// returned by the neighbour searches are appended to `reads`.
    fn smooth_decision(
        &self,
        ps: &Parts,
        bb: &[BlobNBox],
        nontext_map: &PixIntegral,
        im_box: &TBox,
        rerotation: FCoord,
        part: u32,
        reads: &mut Vec<u32>,
    ) -> Option<(FlowType, RegionType)> {
        let part_box = ps[part].bounding_box;
        let mut best_type = RegionType::Unknown;
        let mut best_dist = i32::MAX;
        let mut max_dist = part_box.width().min(part_box.height());
        max_dist = (max_dist * K_MAX_NEIGHBOUR_DIST_FACTOR).max(self.gridsize() * 2);
        let mut any_image = false;
        let mut all_image = true;
        for d in [BND_LEFT, BND_BELOW, BND_RIGHT, BND_ABOVE] {
            let (t, dist) = self.smooth_in_one_direction(
                ps,
                bb,
                d,
                nontext_map,
                im_box,
                rerotation,
                part,
                reads,
            );
            if t != RegionType::Unknown && dist < best_dist {
                best_dist = dist;
                best_type = t;
            }
            if t == RegionType::PolyImage {
                any_image = true;
            } else {
                all_image = false;
            }
        }
        if best_dist > max_dist {
            return None;
        }
        if ps[part].flow == FlowType::StrongChain && !all_image {
            return None;
        }
        let mut new_type = ps[part].blob_type;
        let mut new_flow = ps[part].flow;
        if best_type == RegionType::Text && !any_image {
            new_flow = FlowType::StrongChain;
            new_type = RegionType::Text;
        } else if best_type == RegionType::VertText && !any_image {
            new_flow = FlowType::StrongChain;
            new_type = RegionType::VertText;
        } else if best_type == RegionType::PolyImage {
            new_flow = FlowType::NonText;
            new_type = RegionType::Unknown;
        }
        if new_type != ps[part].blob_type || new_flow != ps[part].flow {
            return Some((new_flow, new_type));
        }
        None
    }

    /// `SmoothInOneDirection(direction, ...)` -> (type, best_distance)
    fn smooth_in_one_direction(
        &self,
        ps: &Parts,
        bb: &[BlobNBox],
        direction: usize,
        nontext_map: &PixIntegral,
        im_box: &TBox,
        rerotation: FCoord,
        part: u32,
        reads: &mut Vec<u32>,
    ) -> (RegionType, i32) {
        let part_box = ps[part].bounding_box;
        let (search_box, dist_scaling) =
            compute_search_box_and_scaling(direction, &part_box, self.gridsize());
        let image_region = any_pixels_in_rotated_box(search_box, im_box, rerotation, nontext_map);
        let dists = self.accumulate_part_distances(
            ps,
            bb,
            part,
            dist_scaling,
            &search_box,
            nontext_map,
            im_box,
            rerotation,
            reads,
        );
        let mut counts = [0usize; NPT_COUNT];
        let image_bias = if image_region {
            K_SMOOTH_DECISION_MARGIN / 2
        } else {
            0
        };
        let text_dir = ps[part].blob_type;
        let flow_type = ps[part].flow;
        let mut best_distance;
        loop {
            let mut min_dist = i32::MAX;
            for i in 0..NPT_COUNT {
                if counts[i] < dists[i].len() && dists[i][counts[i]] < min_dist {
                    min_dist = dists[i][counts[i]];
                }
            }
            for i in 0..NPT_COUNT {
                while counts[i] < dists[i].len() && dists[i][counts[i]] <= min_dist {
                    counts[i] += 1;
                }
            }
            best_distance = min_dist;
            let image_count = counts[NPT_IMAGE] as i32;
            let htext_score = counts[NPT_HTEXT] as i32 + counts[NPT_WEAK_HTEXT] as i32
                - (image_count + counts[NPT_WEAK_VTEXT] as i32);
            let vtext_score = counts[NPT_VTEXT] as i32 + counts[NPT_WEAK_VTEXT] as i32
                - (image_count + counts[NPT_WEAK_HTEXT] as i32);
            if image_count > 0
                && image_bias - htext_score >= K_SMOOTH_DECISION_MARGIN
                && image_bias - vtext_score >= K_SMOOTH_DECISION_MARGIN
            {
                best_distance = dists[NPT_IMAGE][0];
                if !dists[NPT_WEAK_VTEXT].is_empty() && best_distance > dists[NPT_WEAK_VTEXT][0] {
                    best_distance = dists[NPT_WEAK_VTEXT][0];
                }
                if !dists[NPT_WEAK_HTEXT].is_empty() && best_distance > dists[NPT_WEAK_HTEXT][0] {
                    best_distance = dists[NPT_WEAK_HTEXT][0];
                }
                return (RegionType::PolyImage, best_distance);
            }
            if (text_dir != RegionType::VertText || flow_type != FlowType::Chain)
                && counts[NPT_HTEXT] > 0
                && htext_score >= K_SMOOTH_DECISION_MARGIN
            {
                return (RegionType::Text, dists[NPT_HTEXT][0]);
            } else if (text_dir != RegionType::Text || flow_type != FlowType::Chain)
                && counts[NPT_VTEXT] > 0
                && vtext_score >= K_SMOOTH_DECISION_MARGIN
            {
                return (RegionType::VertText, dists[NPT_VTEXT][0]);
            }
            // C++ equivalent `do { ... } while (min_dist < INT32_MAX);` (colpartitiongrid.cpp:1638):
            // the loop exits on the sentinel value. Identical to `>= i32::MAX`, but since there is nothing
            // above `i32::MAX`, `==` is enough (clippy::absurd_extreme_comparisons).
            if min_dist == i32::MAX {
                break;
            }
        }
        (RegionType::Unknown, best_distance)
    }

    /// `AccumulatePartDistances`
    fn accumulate_part_distances(
        &self,
        ps: &Parts,
        bb: &[BlobNBox],
        base_part: u32,
        dist_scaling: ICoord,
        search_box: &TBox,
        nontext_map: &PixIntegral,
        im_box: &TBox,
        rerotation: FCoord,
        reads: &mut Vec<u32>,
    ) -> [Vec<i32>; NPT_COUNT] {
        let part_box = ps[base_part].bounding_box;
        let mut dists: [Vec<i32>; NPT_COUNT] = Default::default();
        let mut rs = GridSearch::new();
        rs.set_unique_mode(true);
        rs.start_rect_search(&self.g, search_box);
        loop {
            let neighbour = self.next_rect(&mut rs, ps);
            if neighbour == NIL {
                break;
            }
            reads.push(neighbour);
            if ps[neighbour].is_unmergeable_type()
                || !ps.confirm_no_tab_violation(bb, base_part, neighbour)
                || neighbour == base_part
            {
                continue;
            }
            let nbox = ps[neighbour].bounding_box;
            let n_type = ps[neighbour].blob_type;
            if (n_type == RegionType::Text || n_type == RegionType::VertText)
                && !blank_image_in_between(&part_box, &nbox, im_box, rerotation, nontext_map)
            {
                continue;
            }
            if is_line_type(n_type) {
                continue;
            }
            let x_gap = part_box.x_gap(&nbox).max(0);
            let y_gap = part_box.y_gap(&nbox).max(0);
            let n_dist = x_gap * dist_scaling.x + y_gap * dist_scaling.y;
            let n_boxes = ps.boxes_count(neighbour).min(K_SMOOTH_DECISION_MARGIN);
            let n_flow = ps[neighbour].flow;
            let idx = if n_flow == FlowType::StrongChain {
                if n_type == RegionType::Text {
                    NPT_HTEXT
                } else {
                    NPT_VTEXT
                }
            } else if (n_type == RegionType::Text || n_type == RegionType::VertText)
                && (n_flow == FlowType::Chain || n_flow == FlowType::Neighbours)
            {
                if n_type == RegionType::Text {
                    NPT_WEAK_HTEXT
                } else {
                    NPT_WEAK_VTEXT
                }
            } else {
                NPT_IMAGE
            };
            for _ in 0..n_boxes {
                dists[idx].push(n_dist);
            }
        }
        for d in dists.iter_mut() {
            d.sort();
        }
        dists
    }

    /// `FindPartitionMargins(columns, part)`
    pub fn find_partition_margins(&self, ps: &mut Parts, sets: &Sets, columns: u32, part: u32) {
        let (l, r) = self.partition_margins(ps, sets, columns, part);
        ps[part].left_margin = l;
        ps[part].right_margin = r;
    }

    /// The (left, right) margins `FindPartitionMargins` assigns.
    fn partition_margins(&self, ps: &Parts, sets: &Sets, columns: u32, part: u32) -> (i32, i32) {
        let bx = ps[part].bounding_box;
        let y = ps[part].mid_y();
        let mut left_margin = self.bleft().x;
        let mut right_margin = self.tright().x;
        if columns != NIL {
            let column = sets.column_containing(ps, columns, bx.l, y);
            if column != NIL {
                left_margin = ps[column].left_at_y(y);
            }
            let column = sets.column_containing(ps, columns, bx.r, y);
            if column != NIL {
                right_margin = ps[column].right_at_y(y);
            }
        }
        left_margin -= K_COLUMN_WIDTH_FACTOR;
        right_margin += K_COLUMN_WIDTH_FACTOR;
        left_margin = self.find_margin(ps, bx.l + bx.height(), true, left_margin, bx.b, bx.t, part);
        right_margin = self.find_margin(
            ps,
            bx.r - bx.height(),
            false,
            right_margin,
            bx.b,
            bx.t,
            part,
        );
        (left_margin, right_margin)
    }

    /// `FindMargin(x, right_to_left, x_limit, y_bottom, y_top, not_this)`
    fn find_margin(
        &self,
        ps: &Parts,
        x: i32,
        right_to_left: bool,
        mut x_limit: i32,
        y_bottom: i32,
        y_top: i32,
        not_this: u32,
    ) -> i32 {
        let height = y_top - y_bottom;
        let mut ss = GridSearch::new();
        ss.set_unique_mode(true);
        ss.start_side_search(&self.g, x, y_bottom, y_top);
        loop {
            let part = ss.next_side_search(&self.g, right_to_left);
            if part == NIL {
                break;
            }
            if part == not_this {
                continue;
            }
            let bx = ps[part].bounding_box;
            let mut min_overlap = height.min(bx.height());
            min_overlap = (min_overlap as f64 * K_MARGIN_OVERLAP_FRACTION + 0.5) as i32;
            let y_overlap = y_top.min(bx.t) - y_bottom.max(bx.b);
            if y_overlap < min_overlap {
                continue;
            }
            let x_edge = if right_to_left { bx.r } else { bx.l };
            if (x_edge < x) != right_to_left {
                continue;
            }
            if (x_edge < x_limit) == right_to_left {
                break;
            }
            x_limit = x_edge;
        }
        x_limit
    }
}

const NPT_HTEXT: usize = 0;
const NPT_VTEXT: usize = 1;
const NPT_WEAK_HTEXT: usize = 2;
const NPT_WEAK_VTEXT: usize = 3;
const NPT_IMAGE: usize = 4;
const NPT_COUNT: usize = 5;

/// `ComputeSearchBoxAndScaling`
fn compute_search_box_and_scaling(
    direction: usize,
    part_box: &TBox,
    min_padding: i32,
) -> (TBox, ICoord) {
    let mut search_box = *part_box;
    let mut padding = part_box.height().min(part_box.width());
    padding = padding.max(min_padding);
    padding *= K_MAX_PAD_FACTOR;
    search_box.pad(padding, padding);
    let scaling = match direction {
        BND_LEFT => {
            search_box.set_left(part_box.l);
            ICoord::new(2, 1)
        }
        BND_BELOW => {
            search_box.set_bottom(part_box.b);
            ICoord::new(1, 2)
        }
        BND_RIGHT => {
            search_box.set_right(part_box.r);
            ICoord::new(2, 1)
        }
        _ => {
            search_box.set_top(part_box.t);
            ICoord::new(1, 2)
        }
    };
    (search_box, scaling)
}
