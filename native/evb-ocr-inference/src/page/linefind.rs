// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/linefind.cpp, src/ccmain/pagesegmain.cpp
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! linefind.cpp port (`LineFinder::FindAndRemoveLines`) and the first steps of AutoPageSeg
//! (`SetupPageSegAndDetectOrientation`: line finding/removal + `ImageFind::FindImages`) combined into
//! `prepare_page_seg`.
//!
//! The image is in Leptonica layout (`Bitmap`, y downwards). No music mask (pageseg_apply_music_mask = false)
//! and no debug images.
#![allow(dead_code)]

use super::alignedblob::{AlignedBlob, AlignedBlobParams};
use super::bbgrid::GridSearch;
use super::blobbox::{BlobNBox, Heap, TabType};
use super::elist::{EIt, ListId, NIL};
use super::geom::{ICoord, TBox};
use super::lept::LBox;
use super::outline::{Bitmap, CBlob, Outlines};
use super::pbits::PBits;
use super::strokew::distance_function_4_8;
use super::tabvector::TabVectors;

const K_THIN_LINE_FRACTION: i32 = 20;
const K_MIN_LINE_LENGTH_FRACTION: i32 = 4;
const K_CRACK_SPACING: i32 = 100;
const K_LINE_FIND_GRID_SIZE: i32 = 50;
const K_MIN_THICK_LINE_WIDTH: i32 = 12;
const K_MAX_LINE_RESIDUE: i32 = 6;
const K_THICK_LENGTH_MULTIPLE: f64 = 0.75;
const K_MAX_NON_LINE_DENSITY: f64 = 0.25;

/// `RemoveUnusedLineSegments`
fn remove_unused_line_segments(
    horizontal_lines: bool,
    bb: &[BlobNBox],
    line_bblobs: &[u32],
    line_pix: &mut PBits,
) {
    let height = line_pix.h;
    for &b in line_bblobs {
        let blob = &bb[b as usize];
        if blob.left_tab_type != TabType::VLine {
            let bx = blob.bx;
            let pixbox = if horizontal_lines {
                LBox::new(bx.b, height - bx.r, bx.height(), bx.width())
            } else {
                LBox::new(bx.l, height - bx.t, bx.width(), bx.height())
            };
            line_pix.clear_in_rect(&pixbox);
        }
    }
}

/// `SubtractLinesAndResidue`
fn subtract_lines_and_residue(line_pix: &PBits, non_line_pix: &PBits, src_pix: &mut PBits) {
    src_pix.subtract_in_place(line_pix);
    let residue_pix = src_pix.subtract(non_line_pix);
    let fat_line_pix = line_pix.dilate_brick(3, 3);
    let fat_line_pix = PBits::seedfill(&fat_line_pix, &residue_pix, 8);
    src_pix.subtract_in_place(&fat_line_pix);
}

/// `MaxStrokeWidth`
fn max_stroke_width(pix: &Bitmap) -> i32 {
    let d = distance_function_4_8(pix);
    d.iter().copied().max().unwrap_or(0) as i32 * 2
}

/// `NumTouchingIntersections`
fn num_touching_intersections(line_box: &LBox, intersection_pix: Option<&PBits>) -> i32 {
    let Some(ip) = intersection_pix else {
        return 0;
    };
    ip.conn_comp_count_in_rect(line_box, 8) as i32
}

/// `CountPixelsAdjacentToLine`
fn count_pixels_adjacent_to_line(line_width: i32, line_box: &LBox, nonline_pix: &PBits) -> i32 {
    let (mut x, mut y, mut box_width, mut box_height) =
        (line_box.x, line_box.y, line_box.w, line_box.h);
    if box_width > box_height {
        let bottom = nonline_pix.h.min(y + box_height + line_width);
        y = 0.max(y - line_width);
        box_height = bottom - y;
    } else {
        let right = nonline_pix.w.min(x + box_width + line_width);
        x = 0.max(x - line_width);
        box_width = right - x;
    }
    nonline_pix.count_in_rect(&LBox::new(x, y, box_width, box_height))
}

/// `FilterFalsePositives`: number of remaining components
fn filter_false_positives(
    resolution: i32,
    nonline_pix: &PBits,
    intersection_pix: Option<&PBits>,
    line_pix: &mut PBits,
) -> i32 {
    let min_thick_length = (resolution as f64 * K_THICK_LENGTH_MULTIPLE) as i32;
    let comps = line_pix.conn_comp(8, true);
    let nboxes = comps.len() as i32;
    let mut remaining_boxes = nboxes;
    for c in &comps {
        let bx = c.bx;
        let (box_width, box_height) = (bx.w, bx.h);
        let max_width = max_stroke_width(c.pix.as_ref().unwrap());
        let mut bad_line = false;
        if box_width >= K_MIN_THICK_LINE_WIDTH
            && box_height >= K_MIN_THICK_LINE_WIDTH
            && box_width < min_thick_length
            && box_height < min_thick_length
            && max_width > K_MIN_THICK_LINE_WIDTH
        {
            bad_line = true;
        }
        if !bad_line && num_touching_intersections(&bx, intersection_pix) < 2 {
            let nonline_count = count_pixels_adjacent_to_line(max_width, &bx, nonline_pix);
            if nonline_count as f64 > (box_height * box_width) as f64 * K_MAX_NON_LINE_DENSITY {
                bad_line = true;
            }
        }
        if bad_line {
            line_pix.clear_in_rect(&bx);
            remaining_boxes -= 1;
        }
    }
    remaining_boxes
}

// ------------------------------------------------------------------ outlines_to_blobs (stepless outlines)
// edgblob.cpp OL_BUCKETS logic; for box outlines (identical to the custom implementation in outline.rs).
const BUCKETSIZE: i32 = 16;
const EDGES_CHILDREN_PER_GRANDCHILD: i32 = 10;
const EDGES_CHILDREN_COUNT_LIMIT: i32 = 45;
const EDGES_CHILDAREA: f64 = 0.5;
const EDGES_BOXAREA: f64 = 0.875;

struct Buckets {
    bxdim: i32,
    lists: Vec<ListId>,
    bl: ICoord,
}

impl Buckets {
    fn range(&self, bx: &TBox) -> (i32, i32, i32, i32) {
        (
            (bx.l - self.bl.x) / BUCKETSIZE,
            (bx.r - self.bl.x) / BUCKETSIZE,
            (bx.b - self.bl.y) / BUCKETSIZE,
            (bx.t - self.bl.y) / BUCKETSIZE,
        )
    }
    fn count_children(&self, s: &Outlines, outline: u32, max_count: i32) -> i32 {
        let olbox = s.ol[outline as usize].bx;
        let (xmin, xmax, ymin, ymax) = self.range(&olbox);
        let mut child_count = 0i32;
        let mut grandchild_count = 0i32;
        let mut parent_area = 0i32;
        let mut max_parent_area;
        let mut parent_box = true;
        for yi in ymin..=ymax {
            for xi in xmin..=xmax {
                let l = self.lists[(yi * self.bxdim + xi) as usize];
                for child in s.links.ids(l) {
                    if child != outline && s.less(child, outline) {
                        child_count += 1;
                        if child_count <= max_count {
                            let max_grand =
                                (max_count - child_count) / EDGES_CHILDREN_PER_GRANDCHILD;
                            if max_grand > 0 {
                                grandchild_count += self.count_children(s, child, max_grand)
                                    * EDGES_CHILDREN_PER_GRANDCHILD;
                            } else {
                                grandchild_count += self.count_children(s, child, 1);
                            }
                        }
                        if child_count + grandchild_count > max_count {
                            return child_count + grandchild_count;
                        }
                        if parent_area == 0 {
                            parent_area = s.ol[outline as usize].outer_area();
                            if parent_area < 0 {
                                parent_area = -parent_area;
                            }
                            max_parent_area =
                                (s.ol[outline as usize].bx.area() as f64 * EDGES_BOXAREA) as f32;
                            if (parent_area as f32) < max_parent_area {
                                parent_box = false;
                            }
                        }
                        if parent_box {
                            let mut child_area = s.ol[child as usize].outer_area();
                            if child_area < 0 {
                                child_area = -child_area;
                            }
                            if (child_area as f64)
                                < s.ol[child as usize].bx.area() as f64 * EDGES_CHILDAREA
                            {
                                return max_count + 1;
                            }
                        }
                    }
                }
            }
        }
        child_count + grandchild_count
    }
    fn extract_children(&self, s: &mut Outlines, outline: u32, it: &mut EIt) {
        let olbox = s.ol[outline as usize].bx;
        let (xmin, xmax, ymin, ymax) = self.range(&olbox);
        for yi in ymin..=ymax {
            for xi in xmin..=xmax {
                let l = self.lists[(yi * self.bxdim + xi) as usize];
                let mut cit = EIt::new(&s.links, l);
                cit.mark_cycle_pt();
                while !cit.cycled_list(&s.links) {
                    if s.less(cit.data(), outline) {
                        let c = cit.extract(&mut s.links);
                        it.add_after_then_move(&mut s.links, c);
                    }
                    cit.forward(&s.links);
                }
            }
        }
    }
}

/// `C_BLOB::ConstructBlobsFromOutlines` (only good blobs are kept)
fn construct_blobs(s: &mut Outlines, good_blob: bool, outline_list: ListId, good: &mut Vec<CBlob>) {
    let nested = s.links.new_list();
    {
        let mut it = EIt::new(&s.links, outline_list);
        while !it.empty(&s.links) {
            let o = it.extract(&mut s.links);
            s.position_outline_pub(o, nested);
            it.forward(&s.links);
        }
    }
    let mut it = EIt::new(&s.links, nested);
    while !it.empty(&s.links) {
        let o = it.extract(&mut s.links);
        let mut blob_is_good = good_blob;
        if !s.is_legally_nested(o) {
            blob_is_good = false;
            let ch = s.ol[o as usize].children;
            it.add_list_after(&mut s.links, ch);
        }
        let blob = s.blob_from_outline(o);
        s.check_inverse_flag_and_direction(blob.outlines);
        if blob_is_good {
            good.push(blob);
        }
        it.forward(&s.links);
    }
}

/// `ConvertBoxaToBlobs`: stepless C_OUTLINEs from Leptonica boxes -> `outlines_to_blobs` -> the boxes of the
/// good blobs (in blob_list order).
fn convert_boxa_to_blobs(image_width: i32, image_height: i32, boxes: &[LBox]) -> Vec<TBox> {
    let mut s = Outlines::new();
    let outlines = s.links.new_list();
    for b in boxes {
        let top_left = ICoord::new(b.x, b.y);
        let bot_right = ICoord::new(b.x + b.w, b.y + b.h);
        let o = s.add(TBox::from_pts(top_left, bot_right), top_left, Vec::new());
        s.links.push_back(outlines, o);
    }
    let (bleft, tright) = (ICoord::new(0, 0), ICoord::new(image_width, image_height));
    let bxdim = (tright.x - bleft.x) / BUCKETSIZE + 1;
    let bydim = (tright.y - bleft.y) / BUCKETSIZE + 1;
    let lists: Vec<ListId> = (0..bxdim * bydim).map(|_| s.links.new_list()).collect();
    let buckets = Buckets {
        bxdim,
        lists,
        bl: bleft,
    };
    // fill_buckets
    {
        let mut it = EIt::new(&s.links, outlines);
        it.mark_cycle_pt();
        while !it.cycled_list(&s.links) {
            let o = it.extract(&mut s.links);
            let b = s.ol[o as usize].bx;
            let idx =
                ((b.b - bleft.y) / BUCKETSIZE * bxdim + (b.l - bleft.x) / BUCKETSIZE) as usize;
            s.links.push_back(buckets.lists[idx], o);
            it.forward(&s.links);
        }
    }
    // empty_buckets
    let mut good = Vec::new();
    let scan_next = |s: &Outlines, from: usize| -> Option<usize> {
        let mut i = from;
        while i < buckets.lists.len() && s.links.empty(buckets.lists[i]) {
            i += 1;
        }
        if i < buckets.lists.len() {
            Some(i)
        } else {
            None
        }
    };
    let Some(mut cur) = scan_next(&s, 0) else {
        return Vec::new();
    };
    let mut bucket_it = EIt::new(&s.links, buckets.lists[cur]);
    let tmp = s.links.new_list();
    while !bucket_it.empty(&s.links) {
        let mut out_it = EIt::new(&s.links, tmp);
        let mut parent_it;
        loop {
            parent_it = bucket_it;
            loop {
                bucket_it.forward(&s.links);
                if bucket_it.at_first(&s.links) || s.less(parent_it.data(), bucket_it.data()) {
                    break;
                }
            }
            if bucket_it.at_first(&s.links) {
                break;
            }
        }
        let p = parent_it.extract(&mut s.links);
        out_it.add_after_then_move(&mut s.links, p);
        let outline = out_it.data();
        let child_count = buckets.count_children(&s, outline, EDGES_CHILDREN_COUNT_LIMIT);
        let good_blob = if child_count > EDGES_CHILDREN_COUNT_LIMIT {
            false
        } else {
            if child_count > 0 {
                buckets.extract_children(&mut s, outline, &mut out_it);
            }
            true
        };
        construct_blobs(&mut s, good_blob, tmp, &mut good);
        match scan_next(&s, cur) {
            Some(i) => {
                cur = i;
                bucket_it.set_to_list(&s.links, buckets.lists[i]);
            }
            None => break,
        }
    }
    let _ = bydim;
    good.iter().map(|b| s.blob_box(b)).collect()
}

/// `GetLineBoxes`: splits the line image (in place), builds BLOBNBOXes from the components.
fn get_line_boxes(
    horizontal_lines: bool,
    pix_lines: &mut PBits,
    pix_intersections: Option<&PBits>,
    heap: &mut Heap,
) -> Vec<u32> {
    let (width, height) = (pix_lines.w, pix_lines.h);
    if horizontal_lines {
        for y in 0..height {
            let mut x = K_CRACK_SPACING;
            while x < width {
                pix_lines.clear(x, y);
                x += K_CRACK_SPACING;
            }
        }
    } else {
        let mut y = K_CRACK_SPACING;
        while y < height {
            pix_lines.row_mut(y as usize).fill(0);
            y += K_CRACK_SPACING;
        }
    }
    let boxes: Vec<LBox> = pix_lines
        .conn_comp(8, false)
        .into_iter()
        .map(|c| c.bx)
        .collect();
    let blob_boxes = convert_boxa_to_blobs(width, height, &boxes);
    let mut out = Vec::with_capacity(blob_boxes.len());
    for bbox in blob_boxes {
        let id = heap.new_bbox(NIL);
        heap.bb[id as usize].set_bounding_box(bbox);
        let lbox = LBox::new(bbox.l, bbox.b, bbox.width(), bbox.height());
        heap.bb[id as usize].line_crossings = num_touching_intersections(&lbox, pix_intersections);
        let new_box = if horizontal_lines {
            TBox::new(height - bbox.t, bbox.l, height - bbox.b, bbox.r)
        } else {
            TBox::new(bbox.l, height - bbox.t, bbox.r, height - bbox.b)
        };
        heap.bb[id as usize].set_bounding_box(new_box);
        out.push(id);
    }
    out
}

/// `FindLineVectors`
fn find_line_vectors(
    bleft: ICoord,
    tright: ICoord,
    bb: &mut [BlobNBox],
    line_bblobs: &[u32],
    vertical_x: &mut i32,
    vertical_y: &mut i32,
    tvs: &mut TabVectors,
    vectors: ListId,
) {
    let mut blob_grid = AlignedBlob::new(K_LINE_FIND_GRID_SIZE, bleft, tright);
    for &b in line_bblobs {
        let blob = &mut bb[b as usize];
        blob.left_tab_type = TabType::MaybeAligned;
        blob.left_rule = bleft.x;
        blob.right_rule = tright.x;
        blob.left_crossing_rule = bleft.x;
        blob.right_crossing_rule = tright.x;
        blob_grid
            .grid
            .insert_bbox(false, true, b, &|i| bb[i as usize].bx);
    }
    if line_bblobs.is_empty() {
        return;
    }
    let mut lsearch = GridSearch::new();
    *vertical_x = 0;
    *vertical_y = 1;
    lsearch.start_full_search(&blob_grid.grid);
    loop {
        let bbox = lsearch.next_full_search(&blob_grid.grid, &|i| bb[i as usize].bx);
        if bbox == NIL {
            break;
        }
        if bb[bbox as usize].left_tab_type == TabType::MaybeAligned {
            let bx = bb[bbox as usize].bx;
            let align_params = AlignedBlobParams::new_vline(*vertical_x, *vertical_y, bx.width());
            if let Some(v) = blob_grid.find_vertical_alignment(
                tvs,
                bb,
                align_params,
                bbox,
                vertical_x,
                vertical_y,
            ) {
                tvs.freeze(v);
                tvs.push_back(vectors, v);
            }
        }
    }
}

/// Line masks (`GetLineMasks` outputs)
struct LineMasks {
    vline: Option<PBits>,
    non_vline: Option<PBits>,
    hline: Option<PBits>,
    non_hline: Option<PBits>,
    intersections: Option<PBits>,
}

/// `GetLineMasks` (no music mask)
fn get_line_masks(resolution: i32, src_pix: &PBits) -> LineMasks {
    let max_line_width = resolution / K_THIN_LINE_FRACTION;
    let min_line_length = resolution / K_MIN_LINE_LENGTH_FRACTION;
    let closing_brick = max_line_width / 3;
    let pix_closed = src_pix.close_brick(closing_brick, closing_brick);
    let pix_solid = pix_closed.open_brick(max_line_width, max_line_width);
    let pix_hollow = pix_closed.subtract(&pix_solid);
    drop(pix_solid);
    // vertical and horizontal opening are independent: parallel
    let (v, hz) = super::par::join(
        || pix_hollow.open_brick(1, min_line_length),
        || pix_hollow.open_brick(min_line_length, 1),
    );
    let (mut pix_vline, mut pix_hline) = (Some(v), Some(hz));
    drop(pix_hollow);
    let v_empty = pix_vline.as_ref().unwrap().is_zero();
    let h_empty = pix_hline.as_ref().unwrap().is_zero();
    drop(pix_closed);
    let mut pix_intersections: Option<PBits> = None;
    let mut extra_non_hlines: Option<PBits> = None;
    // image without lines (both branches use the same one)
    let pix_nonlines: Option<PBits> = if !v_empty {
        let vl = pix_vline.as_ref().unwrap();
        let mut nl = src_pix.subtract(vl);
        if !h_empty {
            let hl = pix_hline.as_ref().unwrap();
            nl.subtract_in_place(hl);
            let inter = vl.and(hl);
            extra_non_hlines = Some(vl.subtract(&inter));
            pix_intersections = Some(inter);
        }
        Some(nl)
    } else if !h_empty {
        Some(src_pix.subtract(pix_hline.as_ref().unwrap()))
    } else {
        None
    };
    // vertical and horizontal branch: reads only the shared inputs, modifies its own line mask -> parallel
    let (nl, inter) = (pix_nonlines.as_ref(), pix_intersections.as_ref());
    // the v branch uses the horizontal mask from BEFORE the h branch's filtering (Tesseract order)
    let hl_ro = if !v_empty && !h_empty {
        pix_hline.clone()
    } else {
        None
    };
    let (pv, ph) = (&mut pix_vline, &mut pix_hline);
    let (pix_non_vline, pix_non_hline) = super::par::join(
        || {
            if v_empty {
                *pv = None;
                return None;
            }
            let nl = nl.unwrap();
            let e = nl.erode_brick(K_MAX_LINE_RESIDUE, 1);
            let mut nv = PBits::seedfill(&e, nl, 8);
            if !h_empty {
                nv.or_in_place(hl_ro.as_ref().unwrap());
                nv.subtract_in_place(inter.unwrap());
            }
            if filter_false_positives(resolution, &nv, inter, pv.as_mut().unwrap()) == 0 {
                *pv = None;
            }
            Some(nv)
        },
        || {
            if h_empty {
                *ph = None;
                return None;
            }
            let nl = nl.unwrap();
            let e = nl.erode_brick(1, K_MAX_LINE_RESIDUE);
            let mut nh = PBits::seedfill(&e, nl, 8);
            if let Some(x) = extra_non_hlines.as_ref() {
                nh.or_in_place(x);
            }
            if filter_false_positives(resolution, &nh, inter, ph.as_mut().unwrap()) == 0 {
                *ph = None;
            }
            Some(nh)
        },
    );
    LineMasks {
        vline: pix_vline,
        non_vline: pix_non_vline,
        hline: pix_hline,
        non_hline: pix_non_hline,
        intersections: pix_intersections,
    }
}

/// `FindAndRemoveVLines`
fn find_and_remove_vlines(
    pix_intersections: Option<&PBits>,
    vertical_x: &mut i32,
    vertical_y: &mut i32,
    pix_vline: &mut Option<PBits>,
    pix_non_vline: Option<&PBits>,
    src_pix: &mut PBits,
    tvs: &mut TabVectors,
    vectors: ListId,
) {
    let Some(vl) = pix_vline.as_mut() else {
        return;
    };
    let mut heap = Heap::new(Outlines::new(), src_pix.w, src_pix.h);
    let line_bblobs = get_line_boxes(false, vl, pix_intersections, &mut heap);
    let (width, height) = (src_pix.w, src_pix.h);
    let bleft = ICoord::new(0, 0);
    let tright = ICoord::new(width, height);
    find_line_vectors(
        bleft,
        tright,
        &mut heap.bb,
        &line_bblobs,
        vertical_x,
        vertical_y,
        tvs,
        vectors,
    );
    if !tvs.l.empty(vectors) {
        remove_unused_line_segments(false, &heap.bb, &line_bblobs, vl);
        subtract_lines_and_residue(vl, pix_non_vline.unwrap(), src_pix);
        let vertical = set_with_shrink(*vertical_x, *vertical_y);
        tvs.merge_similar_tab_vectors(&heap.bb, vertical, vectors, None);
    } else {
        *pix_vline = None;
    }
}

/// `FindAndRemoveHLines`
fn find_and_remove_hlines(
    pix_intersections: Option<&PBits>,
    mut vertical_x: i32,
    mut vertical_y: i32,
    pix_hline: &mut Option<PBits>,
    pix_non_hline: Option<&PBits>,
    src_pix: &mut PBits,
    tvs: &mut TabVectors,
    vectors: ListId,
) {
    let Some(hl) = pix_hline.as_mut() else {
        return;
    };
    let mut heap = Heap::new(Outlines::new(), src_pix.w, src_pix.h);
    let line_bblobs = get_line_boxes(true, hl, pix_intersections, &mut heap);
    let (width, height) = (src_pix.w, src_pix.h);
    let bleft = ICoord::new(0, 0);
    let tright = ICoord::new(height, width);
    find_line_vectors(
        bleft,
        tright,
        &mut heap.bb,
        &line_bblobs,
        &mut vertical_x,
        &mut vertical_y,
        tvs,
        vectors,
    );
    if !tvs.l.empty(vectors) {
        remove_unused_line_segments(true, &heap.bb, &line_bblobs, hl);
        subtract_lines_and_residue(hl, pix_non_hline.unwrap(), src_pix);
        let vertical = set_with_shrink(vertical_x, vertical_y);
        tvs.merge_similar_tab_vectors(&heap.bb, vertical, vectors, None);
        for id in tvs.ids(vectors) {
            tvs.v[id as usize].xy_flip();
        }
    } else {
        *pix_hline = None;
    }
}

/// `ICOORD::set_with_shrink`
pub fn set_with_shrink(x: i32, y: i32) -> ICoord {
    let mut factor = 1;
    let max_extent = x.abs().max(y.abs());
    if max_extent > i16::MAX as i32 {
        factor = max_extent / i16::MAX as i32 + 1;
    }
    ICoord::new((x / factor) as i16 as i32, (y / factor) as i16 as i32)
}

/// `LineFinder::FindAndRemoveLines`: finds the lines, removes them from `pix`; the vertical/horizontal line
/// vectors are appended to the `v_lines` / `h_lines` lists; `vertical_x/y` is the sum of the vertical line vectors.
pub fn find_and_remove_lines(
    resolution: i32,
    pix_bytes: &mut Bitmap,
    vertical_x: &mut i32,
    vertical_y: &mut i32,
    tvs: &mut TabVectors,
    v_lines: ListId,
    h_lines: ListId,
) {
    find_and_remove_lines_bits(
        resolution, pix_bytes, vertical_x, vertical_y, tvs, v_lines, h_lines,
    );
}

/// [`find_and_remove_lines`] also returning the packed image after the line removal (identical to `pix_bytes`).
pub fn find_and_remove_lines_bits(
    resolution: i32,
    pix_bytes: &mut Bitmap,
    vertical_x: &mut i32,
    vertical_y: &mut i32,
    tvs: &mut TabVectors,
    v_lines: ListId,
    h_lines: ListId,
) -> PBits {
    // packed 1 bpp throughout (pixel-for-pixel the byte operations); written back only if lines were removed
    let mut packed = PBits::from_bitmap(pix_bytes);
    let pix = &mut packed;
    let before = pix.count();
    // the byte image is not read during the line search: release it (rebuilt below) so that the search's
    // packed masks are not added on top of it
    let big = pix_bytes.data.len() >= 1 << 22;
    if big {
        pix_bytes.data = Vec::new();
    }
    find_and_remove_lines_packed(
        resolution, pix, vertical_x, vertical_y, tvs, v_lines, h_lines,
    );
    if big {
        let mut b = Bitmap::new(pix.w, pix.h);
        pix.write_to(&mut b);
        *pix_bytes = b;
    } else if pix.count() != before {
        pix.write_to(pix_bytes);
    }
    packed
}

/// [`find_and_remove_lines`] on the packed image.
fn find_and_remove_lines_packed(
    resolution: i32,
    pix: &mut PBits,
    vertical_x: &mut i32,
    vertical_y: &mut i32,
    tvs: &mut TabVectors,
    v_lines: ListId,
    h_lines: ListId,
) {
    let m = get_line_masks(resolution, pix);
    let LineMasks {
        vline: mut pix_vline,
        non_vline,
        hline: mut pix_hline,
        non_hline,
        intersections,
    } = m;
    find_and_remove_vlines(
        intersections.as_ref(),
        vertical_x,
        vertical_y,
        &mut pix_vline,
        non_vline.as_ref(),
        pix,
        tvs,
        v_lines,
    );
    drop(intersections);
    let mut pix_intersections: Option<PBits> = None;
    if pix_hline.is_some() {
        if let Some(vl) = pix_vline.as_ref() {
            pix_intersections = Some(vl.and(pix_hline.as_ref().unwrap()));
        }
        if filter_false_positives(
            resolution,
            non_hline.as_ref().unwrap(),
            pix_intersections.as_ref(),
            pix_hline.as_mut().unwrap(),
        ) == 0
        {
            pix_hline = None;
        }
    }
    find_and_remove_hlines(
        pix_intersections.as_ref(),
        *vertical_x,
        *vertical_y,
        &mut pix_hline,
        non_hline.as_ref(),
        pix,
        tvs,
        h_lines,
    );
    if let (Some(vl), Some(hl)) = (pix_vline.as_ref(), pix_hline.as_ref()) {
        let inter = vl.and(hl);
        let residue = inter.dilate_brick(5, 5);
        let residue = PBits::seedfill(&residue, pix, 8);
        pix.subtract_in_place(&residue);
    }
}

/// Result of the AutoPageSeg preparation.
#[derive(Clone, Debug)]
pub struct PagePrep {
    /// TabVector store (the v_lines and h_lines lists live inside it)
    pub tvs: TabVectors,
    /// vertical line vectors (TabVector_LIST); empty if col_find is off
    pub v_lines: ListId,
    /// horizontal line vectors (TabVector_LIST)
    pub h_lines: ListId,
    pub vertical_x: i32,
    pub vertical_y: i32,
    /// `ImageFind::FindImages` photo mask (in Tesseract always a non-empty Pix; here
    /// always Some, all-zero if necessary)
    pub photo_mask: Option<Bitmap>,
    /// the image after the line removal, packed ([`prepare_lines`]; shared with the photo mask search)
    pub bits: Option<PBits>,
}

/// The part of `Tesseract::SetupPageSegAndDetectOrientation` before `find_components`: finds and removes
/// the lines from `bin`, finds the photo mask. `col_find` = PSM_COL_FIND_ENABLED(psm); if off, v_lines
/// is emptied (vertical_x/y is preserved).
pub fn prepare_page_seg(bin: &mut Bitmap, resolution: i32, col_find: bool) -> PagePrep {
    let mut p = prepare_lines(bin, resolution, col_find);
    let bits = p.bits.take().expect("prepare_lines packs the image");
    p.photo_mask = Some(super::imagefind::find_images_packed(&bits).to_bitmap());
    p
}

/// The part of [`prepare_page_seg`] excluding the photo mask (`ImageFind::FindImages`): finds and removes
/// the lines from `bin`. The mask is computed by the caller (e.g. in parallel with component finding).
pub fn prepare_lines(bin: &mut Bitmap, resolution: i32, col_find: bool) -> PagePrep {
    let mut tvs = TabVectors::new();
    let v_lines = tvs.new_list();
    let h_lines = tvs.new_list();
    let mut vertical_x = 0;
    let mut vertical_y = 1;
    let bits = find_and_remove_lines_bits(
        resolution,
        bin,
        &mut vertical_x,
        &mut vertical_y,
        &mut tvs,
        v_lines,
        h_lines,
    );
    if !col_find {
        tvs.clear_list(v_lines);
    }
    PagePrep {
        tvs,
        v_lines,
        h_lines,
        vertical_x,
        vertical_y,
        photo_mask: None,
        bits: Some(bits),
    }
}
