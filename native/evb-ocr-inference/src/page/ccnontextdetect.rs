// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/ccnontextdetect.cpp
//   Copyright 2011 Google Inc. All Rights Reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! ccnontextdetect.cpp port: CCNonTextDetect — produces a non-text (image) mask from small/noise blob
//! density; marks large/medium blobs inside images into the mask and removes them from the lists.
#![allow(dead_code)]

use super::bbgrid::{BBGrid, GridSearch, IntGrid};
use super::blobbox::Heap;
use super::elist::{EIt, ListId, NIL};
use super::geom::{ICoord, TBox, int_cast_rounded};
use super::lept::{self, LBox};
use super::outline::Bitmap;
use super::pbits::PBits;

const K_MAX_SMALL_NEIGHBOURS_PER_PIX: f64 = 1.0 / 32.0;
const K_MAX_LARGE_OVERLAPS_WITH_SMALL: i32 = 3;
const K_MAX_MEDIUM_OVERLAPS_WITH_SMALL: i32 = 12;
const K_MAX_LARGE_OVERLAPS_WITH_MEDIUM: i32 = 12;
const K_ORIGINAL_NOISE_MULTIPLE: i32 = 8;
const K_PHOTO_OFFSET_FRACTION: f64 = 0.375;
const K_MIN_GOOD_TEXT_PA_RATIO: f64 = 1.5;
/// imagefind.h `kNoisePadding`
pub const K_NOISE_PADDING: i32 = 4;

/// `BlobGrid::InsertBlobList`: unjoined blobs by x/y extent
pub fn insert_blob_list(g: &mut BBGrid, h: &Heap, l: ListId) {
    for b in h.bbl.ids(l) {
        if !h.bb[b as usize].joined {
            g.insert_bbox(true, true, b, &|i| h.bb[i as usize].bx);
        }
    }
}

/// `ImageFind::BoundsWithinRect(pix, &x_start, &y_start, &x_end, &y_end)`
pub fn bounds_within_rect(
    pix: &Bitmap,
    x_start: &mut i32,
    y_start: &mut i32,
    x_end: &mut i32,
    y_end: &mut i32,
) -> bool {
    let input = lept::box_create(*x_start, *y_start, *x_end - *x_start, *y_end - *y_start);
    match lept::clip_box_to_foreground(pix, input) {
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

/// [`bounds_within_rect`] on a packed image.
fn bounds_within_rect_bits(
    pix: &PBits,
    x_start: &mut i32,
    y_start: &mut i32,
    x_end: &mut i32,
    y_end: &mut i32,
) -> bool {
    let input = lept::box_create(*x_start, *y_start, *x_end - *x_start, *y_end - *y_start);
    match pix.clip_box_to_foreground(input) {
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

struct NonText {
    grid: BBGrid,
    max_noise_count: i32,
    noise_density: IntGrid,
}

/// `CCNonTextDetect(gridsize, bleft, tright).ComputeNonTextMask(debug, photo_map, blob_block)`
pub fn compute_non_text_mask(
    h: &mut Heap,
    gridsize: i32,
    bleft: ICoord,
    tright: ICoord,
    photo_map: &mut PBits,
    tb: u32,
) -> PBits {
    let mut nt = NonText {
        grid: BBGrid::new(gridsize, bleft, tright),
        max_noise_count: (K_MAX_SMALL_NEIGHBOURS_PER_PIX * gridsize as f64 * gridsize as f64)
            as i32,
        noise_density: IntGrid::default(),
    };
    let t = &h.to_blocks[tb as usize];
    let (blobs, small, noise, large) = (t.blobs, t.small_blobs, t.noise_blobs, t.large_blobs);
    insert_blob_list(&mut nt.grid, h, small);
    insert_blob_list(&mut nt.grid, h, noise);
    let mut good_grid = BBGrid::new(gridsize, bleft, tright);
    for b in h.bbl.ids(blobs) {
        let c = h.bb[b as usize].cblob;
        let mut perimeter_area_ratio = h.cblob_perimeter(c) as f64 / 4.0;
        perimeter_area_ratio *= perimeter_area_ratio / h.bb[b as usize].area as f64;
        let bxf = |i: u32| h.bb[i as usize].bx;
        if h.bb[b as usize].good_text_blob() == 0 || perimeter_area_ratio < K_MIN_GOOD_TEXT_PA_RATIO
        {
            nt.grid.insert_bbox(true, true, b, &bxf);
        } else {
            good_grid.insert_bbox(true, true, b, &bxf);
        }
    }
    nt.noise_density = nt.compute_noise_density(photo_map, &good_grid);
    drop(good_grid);
    let mut pix = nt.noise_density.threshold_to_bits(nt.max_noise_count);
    nt.mark_and_delete_non_text_blobs(h, large, K_MAX_LARGE_OVERLAPS_WITH_SMALL, &mut pix);
    nt.mark_and_delete_non_text_blobs(h, blobs, K_MAX_MEDIUM_OVERLAPS_WITH_SMALL, &mut pix);
    nt.grid.clear();
    insert_blob_list(&mut nt.grid, h, blobs);
    nt.mark_and_delete_non_text_blobs(h, large, K_MAX_LARGE_OVERLAPS_WITH_MEDIUM, &mut pix);
    nt.grid.clear();
    nt.mark_and_delete_non_text_blobs(h, noise, -1, &mut pix);
    nt.mark_and_delete_non_text_blobs(h, small, -1, &mut pix);
    nt.mark_and_delete_non_text_blobs(h, blobs, -1, &mut pix);
    pix
}

/// `AttemptBoxExpansion`
fn attempt_box_expansion(bx: &TBox, noise_density: &IntGrid, pad: i32) -> TBox {
    let mut e = *bx;
    e.set_right(bx.r + pad);
    if !noise_density.any_zero_in_rect(&e) {
        return e;
    }
    e = *bx;
    e.set_left(bx.l - pad);
    if !noise_density.any_zero_in_rect(&e) {
        return e;
    }
    e = *bx;
    e.set_top(bx.t + pad);
    if !noise_density.any_zero_in_rect(&e) {
        return e;
    }
    e = *bx;
    e.set_bottom(bx.b + pad);
    if !noise_density.any_zero_in_rect(&e) {
        return e;
    }
    e = *bx;
    e.pad(K_NOISE_PADDING, K_NOISE_PADDING);
    if !noise_density.any_zero_in_rect(&e) {
        return e;
    }
    *bx
}

impl NonText {
    /// `ComputeNoiseDensity(debug, photo_map, good_grid)`
    fn compute_noise_density(&self, photo_map: &PBits, good_grid: &BBGrid) -> IntGrid {
        let noise_counts = self.grid.count_cell_elements();
        let mut noise_density = noise_counts.neighbourhood_sum();
        let good_counts = good_grid.count_cell_elements();
        let height = photo_map.h;
        let photo_offset = int_cast_rounded(self.max_noise_count as f64 * K_PHOTO_OFFSET_FRACTION);
        let gs = self.grid.gridsize();
        for y in 0..self.grid.gridheight() {
            for x in 0..self.grid.gridwidth() {
                let noise = noise_density.cell(x, y);
                if self.max_noise_count < noise + photo_offset && noise <= self.max_noise_count {
                    let mut left = x * gs;
                    let mut right = left + gs;
                    let mut bottom = height - y * gs;
                    let mut top = bottom - gs;
                    if bounds_within_rect_bits(
                        photo_map,
                        &mut left,
                        &mut top,
                        &mut right,
                        &mut bottom,
                    ) {
                        noise_density.set_cell(x, y, noise + photo_offset);
                    }
                }
                if noise > self.max_noise_count
                    && good_counts.cell(x, y) > 0
                    && noise_counts.cell(x, y) * K_ORIGINAL_NOISE_MULTIPLE <= self.max_noise_count
                {
                    noise_density.set_cell(x, y, 0);
                }
            }
        }
        noise_density
    }

    /// `MarkAndDeleteNonTextBlobs(blobs, max_blob_overlaps, win, ok_color, nontext_mask)`
    fn mark_and_delete_non_text_blobs(
        &self,
        h: &mut Heap,
        blobs: ListId,
        max_blob_overlaps: i32,
        nontext_mask: &mut PBits,
    ) {
        let gs = self.grid.gridsize();
        let imageheight = self.grid.tright().y - self.grid.bleft().x;
        let mut it = EIt::new(&h.bbl, blobs);
        it.mark_cycle_pt();
        while !it.cycled_list(&h.bbl) {
            let blob = it.data();
            let mut bx = h.bb[blob as usize].bx;
            if !self
                .noise_density
                .rect_mostly_over_threshold(&bx, self.max_noise_count)
                && (max_blob_overlaps < 0
                    || !self.blob_overlaps_too_much(h, blob, max_blob_overlaps))
            {
                h.bb[blob as usize].clear_neighbours();
            } else {
                if self.noise_density.any_zero_in_rect(&bx) {
                    let c = h.bb[blob as usize].cblob;
                    let blob_pix = render_outline(h, c);
                    nontext_mask.or_bitmap_at(bx.l, imageheight - bx.t, &blob_pix);
                } else {
                    if bx.area() < gs * gs {
                        bx = attempt_box_expansion(&bx, &self.noise_density, gs);
                    }
                    nontext_mask.set_in_rect(&LBox::new(
                        bx.l,
                        imageheight - bx.t,
                        bx.width(),
                        bx.height(),
                    ));
                }
                // delete blob->remove_cblob(); blob to the dead list
                h.bb[blob as usize].cblob = NIL;
                it.extract(&mut h.bbl);
            }
            it.forward(&h.bbl);
        }
    }

    /// `BlobOverlapsTooMuch(blob, max_overlaps)`
    fn blob_overlaps_too_much(&self, h: &Heap, blob: u32, max_overlaps: i32) -> bool {
        let mut rs = GridSearch::new();
        let bx = h.bb[blob as usize].bx;
        rs.start_rect_search(&self.grid, &bx);
        rs.set_unique_mode(true);
        let mut overlap_count = 0;
        while overlap_count <= max_overlaps {
            let n = rs.next_rect_search(&self.grid, &|i| h.bb[i as usize].bx);
            if n == NIL {
                break;
            }
            if bx.major_overlap(&h.bb[n as usize].bx) {
                overlap_count += 1;
                if overlap_count > max_overlaps {
                    return true;
                }
            }
        }
        false
    }
}

/// `C_BLOB::render_outline`: outline pixels only (no fill), sized to the blob box
pub fn render_outline(h: &Heap, c: u32) -> Bitmap {
    let bx = h.cblob_box(c);
    let mut pix = Bitmap::new(bx.width(), bx.height());
    let l = h.cblobs[c as usize].outlines;
    render_outline_list(h, l, bx.l, bx.t, &mut pix);
    pix
}

fn set_px(pix: &mut Bitmap, x: i32, y: i32) {
    if x >= 0 && y >= 0 && x < pix.w && y < pix.h {
        pix.set(x, y, true);
    }
}

fn render_outline_list(h: &Heap, l: ListId, left: i32, top: i32, pix: &mut Bitmap) {
    for o in h.ols.links.ids(l) {
        let ol = h.ols.get(o);
        let mut pos = ol.start;
        for i in 0..ol.steps.len() {
            let st = ol.step(i);
            if st.y < 0 {
                set_px(pix, pos.x - left, top - pos.y);
            } else if st.y > 0 {
                set_px(pix, pos.x - left - 1, top - pos.y - 1);
            } else if st.x < 0 {
                set_px(pix, pos.x - left - 1, top - pos.y);
            } else if st.x > 0 {
                set_px(pix, pos.x - left, top - pos.y - 1);
            }
            pos += st;
        }
        // Tesseract: child outlines are not drawn (render_outline_list_outline is not recursive)
    }
}
