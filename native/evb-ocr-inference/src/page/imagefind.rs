// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/imagefind.cpp
//   (C) Copyright 2008, Google Inc.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/pageseg.c, src/pix5.c, src/boxbasic.c, src/boxfunc1.c
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, sections 1 and 2.

//! Port of imagefind.cpp: `ImageFind::FindImages` (photo region mask via the Leptonica halftone mask).
//! Leptonica `pixGenerateHalftoneMask` (pageseg.c) is here too. Also `FindImagePartitions` /
//! `TransferImagePartsToImageMask` and their helpers (building image ColPartitions from the mask).
#![allow(dead_code)]

use super::bbgrid::GridSearch;
use super::blobbox::{BND_ABOVE, BND_BELOW, BND_LEFT, BND_RIGHT, FlowType, Heap, RegionType};
use super::colpart::Parts;
use super::colpartgrid::{PartGrid, any_pixels_in_rotated_box};
pub use super::colpartgrid::{blank_image_in_between, count_pixels_in_rotated_box};
use super::elist::{EIt, ListId, NIL};
use super::geom::{FCoord, TBox};
use super::lept::{self, LBox};
use super::ocr::PolyType;
use super::outline::Bitmap;
use super::pbits::PBits;
use super::pbits::WordCounts;

const K_MIN_IMAGE_FIND_SIZE: i32 = 100;

/// `pixGenerateHalftoneMask(pixs, NULL, &htfound, NULL)`: (mask, found); None if the image is < 100.
pub fn generate_halftone_mask(pixs: &Bitmap) -> Option<(Bitmap, bool)> {
    generate_halftone_mask_p(&PBits::from_bitmap(pixs)).map(|(m, f)| (m.to_bitmap(), f))
}

/// [`generate_halftone_mask`] on packed images.
fn generate_halftone_mask_p(pixs: &PBits) -> Option<(PBits, bool)> {
    if pixs.w < 100 || pixs.h < 100 {
        return None;
    }
    // halftone seed at 8x reduction
    let pix1 = pixs.reduce_cascade([4, 4, 0, 0]);
    let pix2 = pix1.open_brick(5, 5);
    if pix2.is_zero() {
        return Some((PBits::new(pix2.w * 4, pix2.h * 4), false));
    }
    let pixhs = pix2.expand_replicate(4);
    // connected-region mask
    let pixhm = pixs.close_safe_brick(4, 4);
    // fill the seed into the mask
    let pixd = PBits::seedfill(&pixhs, &pixhm, 4);
    let found = !pixd.is_zero();
    Some((pixd, found))
}

/// `ImageFind::FindImages`: photo mask the same size as the input (all zero if none is found).
/// Computed on packed 1 bpp images (pixel-for-pixel the byte operations).
pub fn find_images(pix: &Bitmap) -> Bitmap {
    find_images_bits(pix).to_bitmap()
}

/// [`find_images`] returning the packed mask (1 bit per pixel; the page-sized masks of the layout analysis
/// are kept packed).
pub fn find_images_bits(pix: &Bitmap) -> PBits {
    find_images_packed(&PBits::from_bitmap(pix))
}

/// [`find_images_bits`] on the packed image.
pub fn find_images_packed(pixp: &PBits) -> PBits {
    let (width, height) = (pixp.w, pixp.h);
    if width / 2 < K_MIN_IMAGE_FIND_SIZE || height / 2 < K_MIN_IMAGE_FIND_SIZE {
        return PBits::new(width, height);
    }
    let pixr = pixp.reduce_cascade([1, 0, 0, 0]);
    let Some((pixht2, ht_found)) = generate_halftone_mask_p(&pixr) else {
        return PBits::new(width, height);
    };
    if !ht_found {
        return PBits::new(width, height);
    }
    let mut pixht = pixht2.expand_replicate(2);
    drop(pixht2);
    // catch the pixels escaping at the mask edges
    let pixt = PBits::seedfill(&pixht, pixp, 8);
    pixht.or_clipped(&pixt);
    // remove lines and bars adjacent to images. Both cascades ([1,1,3,3] and [1,1,1,1]) start with the
    // same two levels: computed once.
    let r2 = pixht.reduce_cascade([1, 1, 0, 0]);
    let pixfinemask = r2.reduce_cascade([3, 3, 0, 0]).dilate_brick(5, 5);
    let pixreduced = r2.reduce_cascade([1, 1, 0, 0]);
    drop(r2);
    let pixreduced2 = pixreduced.reduce_cascade([3, 3, 3, 0]).dilate_brick(5, 5);
    let mut pixcoarsemask = pixreduced2.expand_replicate(8);
    pixcoarsemask.and_clipped(&pixfinemask);
    let pixcoarsemask = pixcoarsemask.dilate_brick(3, 3);
    let pixmask = pixcoarsemask.expand_replicate(16);
    pixht.and_clipped(&pixmask);
    // result: the input's size, pixht OR-ed in at the origin
    if pixht.w == width && pixht.h == height {
        return pixht;
    }
    let mut result = PBits::new(width, height);
    result.or_clipped(&pixht);
    result
}

// ------------------------------------------------------------------ image partitions (FindImagePartitions)

/// Fraction of black pixels that may be dropped from a nearly rectangular image
const K_MIN_RECTANGULAR_FRACTION: f64 = 0.125;
/// Fraction at which the image counts as fully used
const K_MAX_RECTANGULAR_FRACTION: f64 = 0.75;
/// Width/height ratio allowed for the transition between the two fractions (~6 degrees of skew)
const K_MAX_RECTANGULAR_GRADIENT: f64 = 0.1;
/// imagefind.h `kNoisePadding`
pub const K_NOISE_PADDING: i32 = 4;

#[inline]
fn w16(v: i32) -> i32 {
    v as i16 as i32
}

/// `HScanForEdge`: looks for an edge pattern from y_start to y_end (y_step) using [x_start, x_end) row counts.
fn h_scan_for_edge(
    pix: &Bitmap,
    x_start: i32,
    x_end: i32,
    min_count: i32,
    mid_width: i32,
    max_count: i32,
    y_end: i32,
    y_step: i32,
    y_start: &mut i32,
) -> bool {
    let mut mid_rows = 0;
    let mut y = *y_start;
    while y != y_end {
        let row = (y * pix.w) as usize;
        let mut pix_count = 0;
        for x in x_start..x_end {
            pix_count += pix.data[row + x as usize] as i32;
        }
        if mid_rows == 0 && pix_count < min_count {
            y += y_step;
            continue;
        }
        if mid_rows == 0 {
            *y_start = y;
        }
        if pix_count > max_count {
            return true;
        }
        mid_rows += 1;
        if mid_rows > mid_width {
            break;
        }
        y += y_step;
    }
    false
}

/// `VScanForEdge`: looks for an edge pattern from x_start to x_end (x_step) using [y_start, y_end) column counts.
fn v_scan_for_edge(
    pix: &Bitmap,
    y_start: i32,
    y_end: i32,
    min_count: i32,
    mid_width: i32,
    max_count: i32,
    x_end: i32,
    x_step: i32,
    x_start: &mut i32,
) -> bool {
    let mut mid_cols = 0;
    let mut x = *x_start;
    while x != x_end {
        let mut pix_count = 0;
        for y in y_start..y_end {
            pix_count += pix.data[(y * pix.w + x) as usize] as i32;
        }
        if mid_cols == 0 && pix_count < min_count {
            x += x_step;
            continue;
        }
        if mid_cols == 0 {
            *x_start = x;
        }
        if pix_count > max_count {
            return true;
        }
        mid_cols += 1;
        if mid_cols > mid_width {
            break;
        }
        x += x_step;
    }
    false
}

/// `pixNearlyRectangular`: (found?, x_start, y_start, x_end, y_end)
fn pix_nearly_rectangular(
    pix: &Bitmap,
    min_fraction: f64,
    max_fraction: f64,
    max_skew_gradient: f64,
) -> (bool, i32, i32, i32, i32) {
    let (mut x_start, mut x_end, mut y_start, mut y_end) = (0, pix.w, 0, pix.h);
    let (mut left_done, mut right_done, mut top_done, mut bottom_done) =
        (false, false, false, false);
    loop {
        let mut any_cut = false;
        // top/bottom edges
        let width = x_end - x_start;
        let mut min_count = (width as f64 * min_fraction) as i32;
        let mut max_count = (width as f64 * max_fraction) as i32;
        let mut edge_width = (width as f64 * max_skew_gradient) as i32;
        if h_scan_for_edge(
            pix,
            x_start,
            x_end,
            min_count,
            edge_width,
            max_count,
            y_end,
            1,
            &mut y_start,
        ) && !top_done
        {
            top_done = true;
            any_cut = true;
        }
        y_end -= 1;
        if h_scan_for_edge(
            pix, x_start, x_end, min_count, edge_width, max_count, y_start, -1, &mut y_end,
        ) && !bottom_done
        {
            bottom_done = true;
            any_cut = true;
        }
        y_end += 1;
        // left/right edges
        let height = y_end - y_start;
        min_count = (height as f64 * min_fraction) as i32;
        max_count = (height as f64 * max_fraction) as i32;
        edge_width = (height as f64 * max_skew_gradient) as i32;
        if v_scan_for_edge(
            pix,
            y_start,
            y_end,
            min_count,
            edge_width,
            max_count,
            x_end,
            1,
            &mut x_start,
        ) && !left_done
        {
            left_done = true;
            any_cut = true;
        }
        x_end -= 1;
        if v_scan_for_edge(
            pix, y_start, y_end, min_count, edge_width, max_count, x_start, -1, &mut x_end,
        ) && !right_done
        {
            right_done = true;
            any_cut = true;
        }
        x_end += 1;
        if !any_cut {
            break;
        }
    }
    (
        left_done && right_done && top_done && bottom_done,
        x_start,
        y_start,
        x_end,
        y_end,
    )
}

/// `ConnCompAndRectangularize`: connected components; the nearly rectangular ones are replaced by a filled
/// rectangle (`None`: the box is all black, no image is materialized).
fn conn_comp_and_rectangularize(pix: &PBits) -> Vec<(LBox, Option<Bitmap>)> {
    let mut out = Vec::new();
    for c in pix.conn_comp(8, true) {
        let img_pix = c.pix.unwrap();
        let (ok, x_start, y_start, x_end, y_end) = pix_nearly_rectangular(
            &img_pix,
            K_MIN_RECTANGULAR_FRACTION,
            K_MAX_RECTANGULAR_FRACTION,
            K_MAX_RECTANGULAR_GRADIENT,
        );
        if ok {
            let b = LBox::new(
                c.bx.x + x_start,
                c.bx.y + y_start,
                x_end - x_start,
                y_end - y_start,
            );
            out.push((b, None));
        } else {
            out.push((c.bx, Some(img_pix)));
        }
    }
    out
}

/// `pixClipToForeground`: the foreground box of the whole image
fn clip_to_foreground(pix: &Bitmap) -> Option<LBox> {
    lept::scan_bounds(pix, 0, 0, pix.w - 1, pix.h - 1)
}

/// Leptonica `boxCreate` (negative x/y are clipped; None if invalid)
fn box_create(mut x: i32, mut y: i32, mut w: i32, mut h: i32) -> Option<LBox> {
    if w < 0 || h < 0 {
        return None;
    }
    if x < 0 {
        w += x;
        x = 0;
        if w <= 0 {
            return None;
        }
    }
    if y < 0 {
        h += y;
        y = 0;
        if h <= 0 {
            return None;
        }
    }
    Some(LBox::new(x, y, w, h))
}

/// `pixClipBoxToForeground(pix, box, NULL, &boxd)`
fn clip_box_to_foreground(pix: &Bitmap, bx: Option<LBox>) -> Option<LBox> {
    let Some(b) = bx else {
        return clip_to_foreground(pix);
    };
    let cbw = b.w.min(pix.w - b.x);
    let cbh = b.h.min(pix.h - b.y);
    if cbw < 0 || cbh < 0 {
        return None;
    }
    let boxt = box_create(b.x, b.y, cbw, cbh)?;
    // pixScanForForeground: boxClipToRectangle
    if boxt.x >= pix.w || boxt.y >= pix.h || boxt.x + boxt.w <= 0 || boxt.y + boxt.h <= 0 {
        return None;
    }
    let c = boxt
        .clip_to(pix.w, pix.h)
        .unwrap_or(LBox::new(boxt.x, boxt.y, 0, 0));
    // four-direction scan = bounding box of the foreground pixels
    lept::scan_bounds(pix, c.x, c.y, c.x + c.w - 1, c.y + c.h - 1)
}

/// `ImageFind::BoundsWithinRect`: shrinks the rectangle to the black pixels inside it; false if there are none.
pub fn bounds_within_rect(
    pix: &Bitmap,
    x_start: &mut i32,
    y_start: &mut i32,
    x_end: &mut i32,
    y_end: &mut i32,
) -> bool {
    let input_box = box_create(*x_start, *y_start, *x_end - *x_start, *y_end - *y_start);
    match clip_box_to_foreground(pix, input_box) {
        Some(b) => {
            *x_start = b.x;
            *y_start = b.y;
            *x_end = b.x + b.w;
            *y_end = b.y + b.h;
            true
        }
        None => false,
    }
}

/// `AttemptToShrinkBox`: shrinks the x bounds of the slice until the outermost columns contain a black pixel.
fn attempt_to_shrink_box(
    rotation: FCoord,
    rerotation: FCoord,
    im_box: &TBox,
    pix: &WordCounts,
    slice: &mut TBox,
) {
    let mut rotated_box = *slice;
    rotated_box.rotate(rerotation);
    let mut rotated_im_box = *im_box;
    rotated_im_box.rotate(rerotation);
    let mut left = rotated_box.l - rotated_im_box.l;
    let mut right = rotated_box.r - rotated_im_box.l;
    let mut top = rotated_im_box.t - rotated_box.t;
    let mut bottom = rotated_im_box.t - rotated_box.b;
    // BoundsWithinRect on the packed image
    let p = pix.bits();
    if let Some(b) = lept::clip_box_to_foreground_with(
        p.w,
        p.h,
        box_create(left, top, right - left, bottom - top),
        |x0, y0, x1, y1| p.scan_bounds(x0, y0, x1, y1),
    ) {
        left = b.x;
        top = b.y;
        right = b.x + b.w;
        bottom = b.y + b.h;
    }
    top = rotated_im_box.t - top;
    bottom = rotated_im_box.t - bottom;
    left += rotated_im_box.l;
    right += rotated_im_box.l;
    rotated_box = TBox::new(w16(left), w16(bottom), w16(right), w16(top));
    rotated_box.rotate(rotation);
    slice.set_left(rotated_box.l);
    slice.set_right(rotated_box.r);
}

/// `CutChunkFromParts`: splits every partition overlapping `bx` into at most 4 parts (in place, in the list).
/// `cnt`: rectangle counts on `pix`.
fn cut_chunk_from_parts(
    h: &mut Heap,
    ps: &mut Parts,
    bx: &TBox,
    im_box: &TBox,
    rotation: FCoord,
    rerotation: FCoord,
    cnt: &WordCounts,
    part_list: ListId,
) {
    assert!(!ps.l.empty(part_list));
    let mut part_it = EIt::new(&ps.l, part_list);
    loop {
        let part = part_it.data();
        let part_box = ps[part].bounding_box;
        if part_box.overlap(bx) {
            let add = |h: &mut Heap, ps: &mut Parts, it: &mut EIt, mut slice: TBox| {
                if any_pixels_in_rotated_box(slice, im_box, rerotation, cnt) {
                    attempt_to_shrink_box(rotation, rerotation, im_box, cnt, &mut slice);
                    let np = ps.fake_partition(
                        h,
                        slice,
                        PolyType::Unknown,
                        RegionType::PolyImage,
                        FlowType::NonText,
                    );
                    it.add_before_stay_put(&mut ps.l, np);
                }
            };
            // top of the box
            if bx.t < part_box.t {
                let mut slice = part_box;
                slice.set_bottom(bx.t);
                add(h, ps, &mut part_it, slice);
            }
            // left of the box
            if bx.l > part_box.l {
                let mut slice = part_box;
                slice.set_right(bx.l);
                if bx.t < part_box.t {
                    slice.set_top(bx.t);
                }
                if bx.b > part_box.b {
                    slice.set_bottom(bx.b);
                }
                add(h, ps, &mut part_it, slice);
            }
            // right of the box
            if bx.r < part_box.r {
                let mut slice = part_box;
                slice.set_left(bx.r);
                if bx.t < part_box.t {
                    slice.set_top(bx.t);
                }
                if bx.b > part_box.b {
                    slice.set_bottom(bx.b);
                }
                add(h, ps, &mut part_it, slice);
            }
            // bottom of the box
            if bx.b > part_box.b {
                let mut slice = part_box;
                slice.set_top(bx.b);
                add(h, ps, &mut part_it, slice);
            }
            ps.delete_boxes(&mut h.bb, part);
            let x = part_it.extract(&mut ps.l);
            ps.delete_part(x);
        }
        part_it.forward(&ps.l);
        if part_it.at_first(&ps.l) {
            break;
        }
    }
}

/// `DivideImageIntoParts`: starts from the image box and splits it into parts without cutting into text.
/// `pix`: the image's pixels (None: all black, `w` x `h`).
fn divide_image_into_parts(
    h: &mut Heap,
    ps: &mut Parts,
    grid: &PartGrid,
    im_box: &TBox,
    rotation: FCoord,
    rerotation: FCoord,
    pix: Option<&Bitmap>,
    (w, hh): (i32, i32),
    rectsearch: &mut GridSearch,
    part_list: ListId,
) {
    // rectangle count table, computed once when first needed
    let integ = std::cell::OnceCell::new();
    let cnt = || {
        integ.get_or_init(|| match pix {
            Some(p) => WordCounts::new(p),
            None => WordCounts::from_bits(PBits::ones(w, hh)),
        })
    };
    let pix_part = ps.fake_partition(
        h,
        *im_box,
        PolyType::Unknown,
        RegionType::RectImage,
        FlowType::NonText,
    );
    let mut part_it = EIt::new(&ps.l, part_list);
    part_it.add_after_then_move(&mut ps.l, pix_part);
    rectsearch.start_rect_search(&grid.g, im_box);
    loop {
        let part = grid.next_rect(rectsearch, ps);
        if part == NIL {
            break;
        }
        let mut part_box = ps[part].bounding_box;
        if part_box.contains(im_box) && ps[part].flow >= FlowType::Chain {
            // the image is entirely inside an existing text partition
            part_it.move_to_first(&ps.l);
            while !part_it.empty(&ps.l) {
                let pp = part_it.extract(&mut ps.l);
                ps.delete_boxes(&mut h.bb, pp);
                ps.delete_part(pp);
                part_it.forward(&ps.l);
            }
        } else if ps[part].flow == FlowType::StrongChain {
            let overlap_box = part_box.intersection(im_box);
            let black_area = count_pixels_in_rotated_box(overlap_box, im_box, rerotation, cnt());
            if black_area * 2 < part_box.area() || !im_box.contains(&part_box) {
                // eat a chunk out of the image (padding so the edges look clean)
                let padding = if ps[part].blob_type == RegionType::VertText {
                    part_box.width()
                } else {
                    part_box.height()
                };
                part_box.set_top(part_box.t + padding / 2);
                part_box.set_bottom(part_box.b - padding / 2);
                cut_chunk_from_parts(
                    h,
                    ps,
                    &part_box,
                    im_box,
                    rotation,
                    rerotation,
                    cnt(),
                    part_list,
                );
            } else {
                // strong overlap with the black area: text on the image
                ps[part].flow = FlowType::TextOnImage;
            }
        }
        if ps.l.empty(part_list) {
            break;
        }
    }
}

#[inline]
fn is_text_flow(f: FlowType) -> bool {
    f == FlowType::StrongChain || f == FlowType::Chain
}

/// `ExpandImageLeft`
fn expand_image_left(bx: &TBox, mut left_limit: i32, grid: &PartGrid, ps: &Parts) -> i32 {
    let mut search = GridSearch::new();
    search.start_side_search(&grid.g, bx.l, bx.b, bx.t);
    let mut found = false;
    loop {
        let part = search.next_side_search(&grid.g, true);
        if part == NIL {
            break;
        }
        if is_text_flow(ps[part].flow) {
            let part_box = ps[part].bounding_box;
            if part_box.y_gap(bx) < 0 {
                if part_box.r > left_limit && part_box.r < bx.l {
                    left_limit = part_box.r;
                }
                found = true;
                break;
            }
        }
    }
    if found {
        let search_box = TBox::new(left_limit, bx.b, bx.l, bx.t);
        search.start_rect_search(&grid.g, &search_box);
        loop {
            let part = grid.next_rect(&mut search, ps);
            if part == NIL {
                break;
            }
            if is_text_flow(ps[part].flow) {
                let part_box = ps[part].bounding_box;
                if part_box.y_gap(bx) < 0 && part_box.r > left_limit && part_box.r < bx.l {
                    left_limit = part_box.r;
                }
            }
        }
    }
    left_limit
}

/// `ExpandImageRight`
fn expand_image_right(bx: &TBox, mut right_limit: i32, grid: &PartGrid, ps: &Parts) -> i32 {
    let mut search = GridSearch::new();
    search.start_side_search(&grid.g, bx.r, bx.b, bx.t);
    let mut found = false;
    loop {
        let part = search.next_side_search(&grid.g, false);
        if part == NIL {
            break;
        }
        if is_text_flow(ps[part].flow) {
            let part_box = ps[part].bounding_box;
            if part_box.y_gap(bx) < 0 {
                if part_box.l < right_limit && part_box.l > bx.r {
                    right_limit = part_box.l;
                }
                found = true;
                break;
            }
        }
    }
    if found {
        let search_box = TBox::new(bx.l, bx.b, right_limit, bx.t);
        search.start_rect_search(&grid.g, &search_box);
        loop {
            let part = grid.next_rect(&mut search, ps);
            if part == NIL {
                break;
            }
            if is_text_flow(ps[part].flow) {
                let part_box = ps[part].bounding_box;
                if part_box.y_gap(bx) < 0 && part_box.l < right_limit && part_box.l > bx.r {
                    right_limit = part_box.l;
                }
            }
        }
    }
    right_limit
}

/// `ExpandImageBottom`
fn expand_image_bottom(bx: &TBox, mut bottom_limit: i32, grid: &PartGrid, ps: &Parts) -> i32 {
    let mut search = GridSearch::new();
    search.start_vertical_search(&grid.g, bx.l, bx.r, bx.b);
    let mut found = false;
    loop {
        let part = search.next_vertical_search(&grid.g, true);
        if part == NIL {
            break;
        }
        if is_text_flow(ps[part].flow) {
            let part_box = ps[part].bounding_box;
            if part_box.x_gap(bx) < 0 {
                if part_box.t > bottom_limit && part_box.t < bx.b {
                    bottom_limit = part_box.t;
                }
                found = true;
                break;
            }
        }
    }
    if found {
        let search_box = TBox::new(bx.l, bottom_limit, bx.r, bx.b);
        search.start_rect_search(&grid.g, &search_box);
        loop {
            let part = grid.next_rect(&mut search, ps);
            if part == NIL {
                break;
            }
            if is_text_flow(ps[part].flow) {
                let part_box = ps[part].bounding_box;
                if part_box.x_gap(bx) < 0 && part_box.t > bottom_limit && part_box.t < bx.b {
                    bottom_limit = part_box.t;
                }
            }
        }
    }
    bottom_limit
}

/// `ExpandImageTop`
fn expand_image_top(bx: &TBox, mut top_limit: i32, grid: &PartGrid, ps: &Parts) -> i32 {
    let mut search = GridSearch::new();
    search.start_vertical_search(&grid.g, bx.l, bx.r, bx.t);
    let mut found = false;
    loop {
        let part = search.next_vertical_search(&grid.g, false);
        if part == NIL {
            break;
        }
        if is_text_flow(ps[part].flow) {
            let part_box = ps[part].bounding_box;
            if part_box.x_gap(bx) < 0 {
                if part_box.b < top_limit && part_box.b > bx.t {
                    top_limit = part_box.b;
                }
                found = true;
                break;
            }
        }
    }
    if found {
        let search_box = TBox::new(bx.l, bx.t, bx.r, top_limit);
        search.start_rect_search(&grid.g, &search_box);
        loop {
            let part = grid.next_rect(&mut search, ps);
            if part == NIL {
                break;
            }
            if is_text_flow(ps[part].flow) {
                let part_box = ps[part].bounding_box;
                if part_box.x_gap(bx) < 0 && part_box.b < top_limit && part_box.b > bx.t {
                    top_limit = part_box.b;
                }
            }
        }
    }
    top_limit
}

/// `ExpandImageDir`: (area increase, expanded box)
fn expand_image_dir(
    dir: usize,
    im_box: &TBox,
    limit_box: &TBox,
    grid: &PartGrid,
    ps: &Parts,
) -> (i32, TBox) {
    let mut expanded = *im_box;
    match dir {
        BND_LEFT => expanded.set_left(expand_image_left(im_box, limit_box.l, grid, ps)),
        BND_RIGHT => expanded.set_right(expand_image_right(im_box, limit_box.r, grid, ps)),
        BND_ABOVE => expanded.set_top(expand_image_top(im_box, limit_box.t, grid, ps)),
        BND_BELOW => expanded.set_bottom(expand_image_bottom(im_box, limit_box.b, grid, ps)),
        _ => return (0, expanded),
    }
    (expanded.area() - im_box.area(), expanded)
}

/// `MaximalImageBoundingBox`: grows the box until it touches text, starting from the direction with the smallest area increase.
fn maximal_image_bounding_box(grid: &PartGrid, ps: &Parts, im_box: &mut TBox) {
    let mut dunnit = [false; 4];
    let limit_box = TBox::new(
        grid.bleft().x,
        grid.bleft().y,
        grid.tright().x,
        grid.tright().y,
    );
    let mut text_box = *im_box;
    for _ in 0..4 {
        let mut best_delta = -1;
        let mut best_dir = BND_LEFT;
        let mut expanded_boxes = [TBox::NULL; 4];
        for dir in 0..4 {
            if !dunnit[dir] {
                let (area_delta, eb) = expand_image_dir(dir, &text_box, &limit_box, grid, ps);
                expanded_boxes[dir] = eb;
                if best_delta < 0 || area_delta < best_delta {
                    best_delta = area_delta;
                    best_dir = dir;
                }
            }
        }
        dunnit[best_dir] = true;
        text_box = expanded_boxes[best_dir];
    }
    *im_box = text_box;
}

/// `DeletePartition`: if it is an image partition, deletes its blobs; otherwise turns the blobs into noise and releases ownership.
fn delete_partition(h: &mut Heap, ps: &mut Parts, part: u32) {
    let t = ps[part].blob_type;
    if t == RegionType::RectImage || t == RegionType::PolyImage {
        ps.delete_boxes(&mut h.bb, part);
    } else {
        ps[part].flow = FlowType::NonText;
        ps[part].blob_type = RegionType::Noise;
        ps.set_blob_types(&mut h.bb, part);
        ps.disown_boxes(&mut h.bb, part);
    }
    ps.delete_part(part);
}

/// `ExpandImageIntoParts`: grows the image partition by swallowing the contained and nearest suitable partitions.
fn expand_image_into_parts(
    h: &mut Heap,
    ps: &mut Parts,
    grid: &mut PartGrid,
    max_image_box: &TBox,
    rectsearch: &mut GridSearch,
    part_ptr: &mut u32,
) -> bool {
    let image_part = *part_ptr;
    let mut im_part_box = ps[image_part].bounding_box;
    rectsearch.start_rect_search(&grid.g, max_image_box);
    let mut best_part = NIL;
    let mut best_dist = 0;
    loop {
        let part = grid.next_rect(rectsearch, ps);
        if part == NIL {
            break;
        }
        let (flow, bt) = (ps[part].flow, ps[part].blob_type);
        if flow == FlowType::StrongChain
            || flow == FlowType::TextOnImage
            || bt == RegionType::PolyImage
        {
            continue;
        }
        let bx = ps[part].bounding_box;
        if max_image_box.contains(&bx) && bt != RegionType::Noise {
            if im_part_box.contains(&bx) {
                // tamamen yut
                grid.gs_remove(rectsearch, ps);
                delete_partition(h, ps, part);
                continue;
            }
            let x_dist = 0.max(bx.x_gap(&im_part_box));
            let y_dist = 0.max(bx.y_gap(&im_part_box));
            let dist = x_dist * x_dist + y_dist * y_dist;
            if dist > bx.area() || dist > im_part_box.area() {
                continue;
            }
            if best_part == NIL || dist < best_dist {
                best_part = part;
                best_dist = dist;
            }
        }
    }
    if best_part != NIL {
        let bx = ps[best_part].bounding_box;
        im_part_box.add(&bx);
        *part_ptr = ps.fake_partition(
            h,
            im_part_box,
            PolyType::Unknown,
            RegionType::RectImage,
            FlowType::NonText,
        );
        delete_partition(h, ps, image_part);
        grid.remove(ps, best_part);
        delete_partition(h, ps, best_part);
        rectsearch.reposition_iterator(&grid.g);
        return true;
    }
    false
}

/// `IntersectArea`
fn intersect_area(bx: &TBox, ps: &Parts, part_list: ListId) -> i32 {
    ps.l.ids(part_list)
        .into_iter()
        .map(|p| bx.intersection(&ps[p].bounding_box).area())
        .sum()
}

/// `TestWeakIntersectedPart`
fn test_weak_intersected_part(im_box: &TBox, ps: &Parts, part_list: ListId, part: u32) -> bool {
    if ps[part].flow < FlowType::StrongChain {
        let part_box = ps[part].bounding_box;
        if im_box.contains(&part_box) {
            let area = part_box.area();
            let ia = intersect_area(&part_box, ps, part_list);
            if area < 2 * ia {
                return true;
            }
        }
    }
    false
}

/// `EliminateWeakParts`
fn eliminate_weak_parts(
    h: &mut Heap,
    ps: &mut Parts,
    grid: &mut PartGrid,
    im_box: &TBox,
    big_parts: ListId,
    part_list: ListId,
) {
    let mut rectsearch = GridSearch::new();
    rectsearch.start_rect_search(&grid.g, im_box);
    loop {
        let part = grid.next_rect(&mut rectsearch, ps);
        if part == NIL {
            break;
        }
        if test_weak_intersected_part(im_box, ps, part_list, part) {
            let t = ps[part].blob_type;
            if t == RegionType::PolyImage || t == RegionType::RectImage {
                grid.gs_remove(&mut rectsearch, ps);
                delete_partition(h, ps, part);
            } else {
                ps[part].flow = FlowType::NonText;
                ps[part].blob_type = RegionType::Noise;
                ps.set_blob_types(&mut h.bb, part);
            }
        }
    }
    let mut big_it = EIt::new(&ps.l, big_parts);
    big_it.mark_cycle_pt();
    while !big_it.cycled_list(&ps.l) {
        let part = big_it.data();
        if test_weak_intersected_part(im_box, ps, part_list, part) {
            let x = big_it.extract(&mut ps.l);
            delete_partition(h, ps, x);
        }
        big_it.forward(&ps.l);
    }
}

/// `ScanForOverlappingText`: true if there is good text overlapping the box; if the padded box has no text at all the box is grown.
fn scan_for_overlapping_text(grid: &PartGrid, ps: &Parts, bx: &mut TBox) -> bool {
    let mut rectsearch = GridSearch::new();
    let mut padded_box = *bx;
    padded_box.pad(K_NOISE_PADDING, K_NOISE_PADDING);
    rectsearch.start_rect_search(&grid.g, &padded_box);
    let mut any_text_in_padded_rect = false;
    loop {
        let part = grid.next_rect(&mut rectsearch, ps);
        if part == NIL {
            break;
        }
        if is_text_flow(ps[part].flow) {
            any_text_in_padded_rect = true;
            if bx.overlap(&ps[part].bounding_box) {
                return true;
            }
        }
    }
    if !any_text_in_padded_rect {
        *bx = padded_box;
    }
    false
}

/// `MarkAndDeleteImageParts`: draws the image partitions in the list onto the mask (unless they clash with strong text) and deletes them.
fn mark_and_delete_image_parts(
    h: &mut Heap,
    ps: &mut Parts,
    grid: &PartGrid,
    rerotate: FCoord,
    image_parts: ListId,
    image_pix: &mut PBits,
) {
    let imageheight = image_pix.h;
    let mut part_it = EIt::new(&ps.l, image_parts);
    while !part_it.empty(&ps.l) {
        let part = part_it.extract(&mut ps.l);
        let mut part_box = ps[part].bounding_box;
        let t = ps[part].blob_type;
        if !scan_for_overlapping_text(grid, ps, &mut part_box)
            || t == RegionType::RectImage
            || t == RegionType::PolyImage
        {
            part_box.rotate(rerotate);
            image_pix.set_in_rect(&LBox::new(
                part_box.l,
                imageheight - part_box.t,
                part_box.width(),
                part_box.height(),
            ));
        }
        delete_partition(h, ps, part);
        part_it.forward(&ps.l);
    }
}

/// `ImageFind::TransferImagePartsToImageMask(rerotation, part_grid, image_mask)`: transfers the image
/// (and noise) partitions of the preceding FindImagePartitions to the mask, removes them from the grid and deletes them.
pub fn transfer_image_parts_to_image_mask(
    h: &mut Heap,
    rerotation: FCoord,
    ps: &mut Parts,
    part_grid: &mut PartGrid,
    image_mask: &mut PBits,
) {
    let parts_list = ps.new_list();
    let mut part_it = EIt::new(&ps.l, parts_list);
    let mut gsearch = GridSearch::new();
    gsearch.start_full_search(&part_grid.g);
    loop {
        let part = part_grid.next_full(&mut gsearch, ps);
        if part == NIL {
            break;
        }
        let t = ps[part].blob_type;
        if t == RegionType::Noise || t == RegionType::RectImage || t == RegionType::PolyImage {
            part_it.add_after_then_move(&mut ps.l, part);
            part_grid.gs_remove(&mut gsearch, ps);
        }
    }
    mark_and_delete_image_parts(h, ps, part_grid, rerotation, parts_list, image_mask);
}

/// `DeleteSmallImages`: does nothing because of `if (part_grid != nullptr) return;` in C++ (kept verbatim).
fn delete_small_images(_part_grid: &mut PartGrid) {}

/// `ImageFind::FindImagePartitions(image_pix, rotation, rerotation, pixa_debug, part_grid, big_parts)`:
/// builds image partitions from the connected components of the mask, cuts into strong text, merges nearby image
/// fragments and adds them to the grid. `image_pix` is not modified.
pub fn find_image_partitions(
    h: &mut Heap,
    image_pix: &mut PBits,
    rotation: FCoord,
    rerotation: FCoord,
    ps: &mut Parts,
    part_grid: &mut PartGrid,
    big_parts: ListId,
) {
    let imageheight = image_pix.h;
    let comps = conn_comp_and_rectangularize(image_pix);
    for (b, pix) in comps {
        let mut im_box = TBox::new(b.x, imageheight - b.y - b.h, b.x + b.w, imageheight - b.y);
        im_box.rotate(rotation);
        let mut rectsearch = GridSearch::new();
        rectsearch.set_unique_mode(true);
        let part_list = ps.new_list();
        divide_image_into_parts(
            h,
            ps,
            part_grid,
            &im_box,
            rotation,
            rerotation,
            pix.as_ref(),
            (b.w, b.h),
            &mut rectsearch,
            part_list,
        );
        if ps.l.empty(part_list) {
            continue;
        }
        let mut part_it = EIt::new(&ps.l, part_list);
        if ps.l.singleton(part_list) {
            // no need to split into polygons: expand without touching strong text and merge the fragmented images
            let mut part = part_it.extract(&mut ps.l);
            let mut text_box = im_box;
            maximal_image_bounding_box(part_grid, ps, &mut text_box);
            while expand_image_into_parts(h, ps, part_grid, &text_box, &mut rectsearch, &mut part) {
            }
            part_it.set_to_list(&ps.l, part_list);
            part_it.add_after_then_move(&mut ps.l, part);
            im_box = ps[part].bounding_box;
        }
        eliminate_weak_parts(h, ps, part_grid, &im_box, big_parts, part_list);
        // put the parts into the grid
        part_it.move_to_first(&ps.l);
        while !part_it.empty(&ps.l) {
            let image_part = part_it.extract(&mut ps.l);
            part_grid.insert(ps, true, true, image_part);
            if !part_it.at_last(&ps.l) {
                let neighbour = part_it.data_relative(&ps.l, 1);
                ps.add_partner(image_part, false, neighbour);
                ps.add_partner(neighbour, true, image_part);
            }
            part_it.forward(&ps.l);
        }
    }
    delete_small_images(part_grid);
}
