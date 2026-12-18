// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/textlineprojection.cpp
//   Copyright 2011 Google Inc. All Rights Reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! textlineprojection.cpp port: TextlineProjection — the projection of blobs spread along the text line
//! direction (8 bpp, scale = resolution/100) and box/partition evaluations on that projection.
#![allow(dead_code)]

use super::blobbox::{BND_ABOVE, BND_BELOW, BND_LEFT, BND_RIGHT, BlobNBox, Heap};
use super::colpart::{ColPartition, Parts};
use super::denorm::Denorm;
use super::elist::{EIt, ListId, NIL};
use super::geom::{FCoord, ICoord, TBox, int_cast_rounded};
use super::lept::{self, Gray8, LBox};
use super::pbits::PBits;

const K_ORIENTED_PAD_FACTOR: i32 = 8;
const K_DEFAULT_PAD_FACTOR: i32 = 2;
const K_WRONG_WAY_PENALTY: i32 = 4;
const K_PARA_PERP_DIST_RATIO: i32 = 4;
const K_MIN_LINE_SPACING_FACTOR: i32 = 4;
const K_MAX_TAB_STOP_OVERRUN: i32 = 6;

/// helpers.h `DivRounded`
pub fn div_rounded(a: i32, b: i32) -> i32 {
    if b < 0 {
        return -div_rounded(a, -b);
    }
    if a >= 0 {
        (a + b / 2) / b
    } else {
        (a - b / 2) / b
    }
}

/// TPOINT (int16 components)
#[derive(Clone, Copy, Debug)]
struct TPoint {
    x: i32,
    y: i32,
}
impl TPoint {
    fn new(x: i32, y: i32) -> TPoint {
        TPoint {
            x: x as i16 as i32,
            y: y as i16 as i32,
        }
    }
}

/// TextlineProjection
pub struct TextlineProjection {
    pub x_origin: i32,
    pub y_origin: i32,
    pub scale_factor: i32,
    /// 8 bpp projection (None = no pix_)
    pub pix: Option<Gray8>,
}

/// `BoundsWithinBox(pix, box)`
fn bounds_within_box(pix: &PBits, bx: &TBox) -> TBox {
    let im_height = pix.h;
    let input = lept::box_create(bx.l, im_height - bx.t, bx.width(), bx.height());
    let mut result = TBox::NULL;
    if let Some(o) = pix.clip_box_to_foreground(input) {
        result.set_left(o.x);
        result.set_right(o.x + o.w);
        result.set_top(im_height - o.y);
        let t = result.t;
        result.set_bottom(t - o.h);
    }
    result
}

/// `TruncateBoxToMissNonText(x_middle, y_middle, split_on_x, nontext_map, bbox)`
fn truncate_box_to_miss_non_text(
    x_middle: i32,
    y_middle: i32,
    split_on_x: bool,
    nontext_map: &PBits,
    bbox: &mut TBox,
) {
    let mut box1 = *bbox;
    let mut box2 = *bbox;
    if split_on_x {
        box1.set_right(x_middle);
        let im = bounds_within_box(nontext_map, &box1);
        if !im.null_box() {
            box1.set_left(im.r);
        }
        box2.set_left(x_middle);
        let im = bounds_within_box(nontext_map, &box2);
        if !im.null_box() {
            box2.set_right(im.l);
        }
    } else {
        box1.set_bottom(y_middle);
        let im = bounds_within_box(nontext_map, &box1);
        if !im.null_box() {
            box1.set_top(im.b);
        }
        box2.set_top(y_middle);
        let im = bounds_within_box(nontext_map, &box2);
        if !im.null_box() {
            box2.set_bottom(im.t);
        }
    }
    box1.add(&box2);
    *bbox = box1;
}

impl TextlineProjection {
    pub fn new(resolution: i32) -> TextlineProjection {
        let mut scale_factor = int_cast_rounded(resolution as f64 / 100.0);
        if scale_factor < 1 {
            scale_factor = 1;
        }
        TextlineProjection {
            x_origin: 0,
            y_origin: 0,
            scale_factor,
            pix: None,
        }
    }

    fn pw(&self) -> i32 {
        self.pix.as_ref().map_or(0, |p| p.w)
    }
    fn ph(&self) -> i32 {
        self.pix.as_ref().map_or(0, |p| p.h)
    }

    /// `ConstructProjection(input_block, rotation, nontext_map)`
    pub fn construct_projection(
        &mut self,
        h: &Heap,
        tb: u32,
        rotation: FCoord,
        nontext_map: &PBits,
    ) {
        let image_box = TBox::new(0, 0, nontext_map.w, nontext_map.h);
        self.x_origin = 0;
        self.y_origin = image_box.height();
        let width = (image_box.width() + self.scale_factor - 1) / self.scale_factor;
        let height = (image_box.height() + self.scale_factor - 1) / self.scale_factor;
        self.pix = Some(Gray8::new(width, height));
        let (blobs, large) = (
            h.to_blocks[tb as usize].blobs,
            h.to_blocks[tb as usize].large_blobs,
        );
        // ProjectBlobs(blobs) + ProjectBlobs(large_blobs): every blob adds 1 to its rectangle, saturating at
        // 255. The pixel values are min(255, number of covering rectangles) whatever the order, so the
        // rectangles are counted at once with a 2D difference array.
        let mut rects = self.blob_rects(h, blobs, rotation, &image_box, nontext_map);
        rects.extend(self.blob_rects(h, large, rotation, &image_box, nontext_map));
        self.add_rectangles_8bit(&rects);
        let final_pix = lept::blockconv(self.pix.as_ref().unwrap(), 1, 1);
        self.pix = Some(final_pix);
    }

    /// `MoveNonTextlineBlobs(blobs, small_blobs)`
    pub fn move_non_textline_blobs(&self, h: &mut Heap, blobs: ListId, small_blobs: ListId) {
        // the test reads only the projection and the blob itself: evaluated in parallel, applied in list order
        let ids = h.bbl.ids(blobs);
        let hr: &Heap = h;
        let moves = super::par::map(&ids, 128, |&b| {
            self.box_out_of_h_textline(&hr.bb[b as usize].bx, None)
                && !hr.bb[b as usize].uniquely_vertical()
        });
        let mut k = 0;
        let mut it = EIt::new(&h.bbl, blobs);
        let mut small_it = EIt::new(&h.bbl, small_blobs);
        it.mark_cycle_pt();
        while !it.cycled_list(&h.bbl) {
            let b = it.data();
            debug_assert_eq!(b, ids[k]);
            let mv = moves[k];
            k += 1;
            if mv {
                h.bb[b as usize].clear_neighbours();
                let e = it.extract(&mut h.bbl);
                small_it.add_to_end(&mut h.bbl, e);
            }
            it.forward(&h.bbl);
        }
    }

    /// `DistanceOfBoxFromPartition(box, part, denorm, debug)`
    pub fn distance_of_box_from_partition(
        &self,
        bx: &TBox,
        part: &ColPartition,
        denorm: &Denorm,
    ) -> i32 {
        let mut part_box = part.bounding_box;
        if part.is_horizontal_type() {
            part_box.set_top(part.median_top);
            part_box.set_bottom(part.median_bottom);
        } else {
            part_box.set_left(part.median_left);
            part_box.set_right(part.median_right);
        }
        self.distance_of_box_from_box(bx, &part_box, part.is_horizontal_type(), Some(denorm))
    }

    /// `DistanceOfBoxFromBox(from_box, to_box, horizontal_textline, denorm, debug)`
    pub fn distance_of_box_from_box(
        &self,
        from_box: &TBox,
        to_box: &TBox,
        horizontal_textline: bool,
        denorm: Option<&Denorm>,
    ) -> i32 {
        let parallel_gap;
        let mut start_pt;
        let mut end_pt;
        if horizontal_textline {
            parallel_gap = from_box.x_gap(to_box) + from_box.width();
            let x = (from_box.l + from_box.r) / 2;
            if from_box.t - to_box.t >= to_box.b - from_box.b {
                let sy = from_box.t;
                start_pt = TPoint::new(x, sy);
                end_pt = TPoint::new(x, to_box.t.min(start_pt.y));
            } else {
                let sy = from_box.b;
                start_pt = TPoint::new(x, sy);
                end_pt = TPoint::new(x, to_box.b.max(start_pt.y));
            }
        } else {
            parallel_gap = from_box.y_gap(to_box) + from_box.height();
            let y = (from_box.b + from_box.t) / 2;
            if from_box.r - to_box.r >= to_box.l - from_box.l {
                start_pt = TPoint::new(from_box.r, y);
                end_pt = TPoint::new(to_box.r.min(start_pt.x), y);
            } else {
                start_pt = TPoint::new(from_box.l, y);
                end_pt = TPoint::new(to_box.l.max(start_pt.x), y);
            }
        }
        let mut perpendicular_gap = 0;
        if start_pt.x != end_pt.x || start_pt.y != end_pt.y {
            if let Some(d) = denorm {
                start_pt = denorm_pt(d, start_pt);
                end_pt = denorm_pt(d, end_pt);
            }
            if (start_pt.y - end_pt.y).abs() >= (start_pt.x - end_pt.x).abs() {
                perpendicular_gap = self.vertical_distance(start_pt.x, start_pt.y, end_pt.y);
            } else {
                perpendicular_gap = self.horizontal_distance(start_pt.x, end_pt.x, start_pt.y);
            }
        }
        perpendicular_gap + parallel_gap / K_PARA_PERP_DIST_RATIO
    }

    /// `VerticalDistance(debug, x, y1, y2)`
    fn vertical_distance(&self, x: i32, y1: i32, y2: i32) -> i32 {
        let x = self.image_x_to_projection_x(x);
        let y1 = self.image_y_to_projection_y(y1);
        let y2 = self.image_y_to_projection_y(y2);
        if y1 == y2 {
            return 0;
        }
        let p = self.pix.as_ref().unwrap();
        let step = if y1 < y2 { 1 } else { -1 };
        let mut prev_pixel = p.get(x, y1);
        let mut distance = 0;
        let mut right_way_steps = 0;
        let mut y = y1;
        while y != y2 {
            let pixel = p.get(x, y + step);
            if pixel < prev_pixel {
                distance += K_WRONG_WAY_PENALTY;
            } else if pixel > prev_pixel {
                right_way_steps += 1;
            } else {
                distance += 1;
            }
            prev_pixel = pixel;
            y += step;
        }
        distance * self.scale_factor + right_way_steps * self.scale_factor / K_WRONG_WAY_PENALTY
    }

    /// `HorizontalDistance(debug, x1, x2, y)`
    fn horizontal_distance(&self, x1: i32, x2: i32, y: i32) -> i32 {
        let x1 = self.image_x_to_projection_x(x1);
        let x2 = self.image_x_to_projection_x(x2);
        let y = self.image_y_to_projection_y(y);
        if x1 == x2 {
            return 0;
        }
        let p = self.pix.as_ref().unwrap();
        let step = if x1 < x2 { 1 } else { -1 };
        let mut prev_pixel = p.get(x1, y);
        let mut distance = 0;
        let mut right_way_steps = 0;
        let mut x = x1;
        while x != x2 {
            let pixel = p.get(x + step, y);
            if pixel < prev_pixel {
                distance += K_WRONG_WAY_PENALTY;
            } else if pixel > prev_pixel {
                right_way_steps += 1;
            } else {
                distance += 1;
            }
            prev_pixel = pixel;
            x += step;
        }
        distance * self.scale_factor + right_way_steps * self.scale_factor / K_WRONG_WAY_PENALTY
    }

    /// `BoxOutOfHTextline(box, denorm, debug)`
    pub fn box_out_of_h_textline(&self, bx: &TBox, denorm: Option<&Denorm>) -> bool {
        let (grad1, grad2, _) = self.evaluate_box_internal(bx, denorm);
        let worst_result = grad1.min(grad2);
        let total_result = grad1 + grad2;
        if total_result >= 6 {
            return false;
        }
        worst_result < 0
    }

    /// `EvaluateColPartition(part, denorm, debug)`
    pub fn evaluate_col_partition(&self, ps: &Parts, p: u32, denorm: Option<&Denorm>) -> i32 {
        let part = &ps[p];
        if ps.is_singleton(p) {
            return self.evaluate_box(&part.bounding_box, denorm);
        }
        let mut bx = part.bounding_box;
        bx.set_left(part.median_left);
        bx.set_right(part.median_right);
        let vresult = self.evaluate_box(&bx, denorm);
        bx = part.bounding_box;
        bx.set_top(part.median_top);
        bx.set_bottom(part.median_bottom);
        let hresult = self.evaluate_box(&bx, denorm);
        if hresult >= -vresult {
            hresult
        } else {
            vresult
        }
    }

    /// `EvaluateBox(box, denorm, debug)`
    pub fn evaluate_box(&self, bx: &TBox, denorm: Option<&Denorm>) -> i32 {
        self.evaluate_box_internal(bx, denorm).2
    }

    /// `EvaluateBoxInternal` -> (hgrad1, hgrad2, result)
    fn evaluate_box_internal(&self, bx: &TBox, denorm: Option<&Denorm>) -> (i32, i32, i32) {
        let top_gradient = self.best_mean_gradient_in_row(denorm, bx.l, bx.r, bx.t, true);
        let bottom_gradient = -self.best_mean_gradient_in_row(denorm, bx.l, bx.r, bx.b, false);
        let left_gradient = self.best_mean_gradient_in_column(denorm, bx.l, bx.b, bx.t, true);
        let right_gradient = -self.best_mean_gradient_in_column(denorm, bx.r, bx.b, bx.t, false);
        let top_clipped = top_gradient.max(0);
        let bottom_clipped = bottom_gradient.max(0);
        let left_clipped = left_gradient.max(0);
        let right_clipped = right_gradient.max(0);
        let result = top_clipped.max(bottom_clipped) - left_clipped.max(right_clipped);
        (top_gradient, bottom_gradient, result)
    }

    /// `BestMeanGradientInRow(denorm, min_x, max_x, y, best_is_max)` (int16 arguments)
    fn best_mean_gradient_in_row(
        &self,
        denorm: Option<&Denorm>,
        min_x: i32,
        max_x: i32,
        y: i32,
        best_is_max: bool,
    ) -> i32 {
        let start_pt = TPoint::new(min_x, y);
        let end_pt = TPoint::new(max_x, y);
        let mut upper = self.mean_pixels_in_line_segment(denorm, -2, start_pt, end_pt);
        let mut lower = self.mean_pixels_in_line_segment(denorm, 2, start_pt, end_pt);
        let mut best_gradient = lower - upper;
        upper = self.mean_pixels_in_line_segment(denorm, -1, start_pt, end_pt);
        lower = self.mean_pixels_in_line_segment(denorm, 3, start_pt, end_pt);
        let mut gradient = lower - upper;
        if (gradient > best_gradient) == best_is_max {
            best_gradient = gradient;
        }
        upper = self.mean_pixels_in_line_segment(denorm, -3, start_pt, end_pt);
        lower = self.mean_pixels_in_line_segment(denorm, 1, start_pt, end_pt);
        gradient = lower - upper;
        if (gradient > best_gradient) == best_is_max {
            best_gradient = gradient;
        }
        best_gradient
    }

    /// `BestMeanGradientInColumn(denorm, x, min_y, max_y, best_is_max)`
    fn best_mean_gradient_in_column(
        &self,
        denorm: Option<&Denorm>,
        x: i32,
        min_y: i32,
        max_y: i32,
        best_is_max: bool,
    ) -> i32 {
        let start_pt = TPoint::new(x, min_y);
        let end_pt = TPoint::new(x, max_y);
        let mut left = self.mean_pixels_in_line_segment(denorm, -2, start_pt, end_pt);
        let mut right = self.mean_pixels_in_line_segment(denorm, 2, start_pt, end_pt);
        let mut best_gradient = right - left;
        left = self.mean_pixels_in_line_segment(denorm, -1, start_pt, end_pt);
        right = self.mean_pixels_in_line_segment(denorm, 3, start_pt, end_pt);
        let mut gradient = right - left;
        if (gradient > best_gradient) == best_is_max {
            best_gradient = gradient;
        }
        left = self.mean_pixels_in_line_segment(denorm, -3, start_pt, end_pt);
        right = self.mean_pixels_in_line_segment(denorm, 1, start_pt, end_pt);
        gradient = right - left;
        if (gradient > best_gradient) == best_is_max {
            best_gradient = gradient;
        }
        best_gradient
    }

    /// `MeanPixelsInLineSegment(denorm, offset, start_pt, end_pt)`
    fn mean_pixels_in_line_segment(
        &self,
        denorm: Option<&Denorm>,
        mut offset: i32,
        mut start_pt: TPoint,
        mut end_pt: TPoint,
    ) -> i32 {
        self.transform_to_pix_coords(denorm, &mut start_pt);
        self.transform_to_pix_coords(denorm, &mut end_pt);
        self.truncate_to_image_bounds(&mut start_pt);
        self.truncate_to_image_bounds(&mut end_pt);
        let p = self.pix.as_ref().unwrap();
        let mut total = 0;
        let count;
        let mut x_delta = end_pt.x - start_pt.x;
        let mut y_delta = end_pt.y - start_pt.y;
        if x_delta.abs() >= y_delta.abs() {
            if x_delta == 0 {
                return 0;
            }
            let x_step = if x_delta > 0 { 1 } else { -1 };
            offset *= x_step;
            start_pt.y = (start_pt.y + offset) as i16 as i32;
            end_pt.y = (end_pt.y + offset) as i16 as i32;
            self.truncate_to_image_bounds(&mut start_pt);
            self.truncate_to_image_bounds(&mut end_pt);
            x_delta = end_pt.x - start_pt.x;
            y_delta = end_pt.y - start_pt.y;
            count = x_delta * x_step + 1;
            let mut x = start_pt.x;
            while x != end_pt.x {
                let y = start_pt.y + div_rounded(y_delta * (x - start_pt.x), x_delta);
                total += p.get(x, y);
                x += x_step;
            }
        } else {
            let y_step = if y_delta > 0 { 1 } else { -1 };
            offset *= -y_step;
            start_pt.x = (start_pt.x + offset) as i16 as i32;
            end_pt.x = (end_pt.x + offset) as i16 as i32;
            self.truncate_to_image_bounds(&mut start_pt);
            self.truncate_to_image_bounds(&mut end_pt);
            x_delta = end_pt.x - start_pt.x;
            y_delta = end_pt.y - start_pt.y;
            count = y_delta * y_step + 1;
            let mut y = start_pt.y;
            while y != end_pt.y {
                let x = start_pt.x + div_rounded(x_delta * (y - start_pt.y), y_delta);
                total += p.get(x, y);
                y += y_step;
            }
        }
        div_rounded(total, count)
    }

    /// `IncrementRectangle8Bit(box)`
    fn increment_rectangle_8bit(&mut self, bx: &TBox) {
        let scaled_left = self.image_x_to_projection_x(bx.l);
        let scaled_top = self.image_y_to_projection_y(bx.t);
        let scaled_right = self.image_x_to_projection_x(bx.r);
        let scaled_bottom = self.image_y_to_projection_y(bx.b);
        let p = self.pix.as_mut().unwrap();
        for y in scaled_top..=scaled_bottom {
            for x in scaled_left..=scaled_right {
                let pixel = p.get(x, y);
                if pixel < 255 {
                    p.set(x, y, (pixel + 1) as u8);
                }
            }
        }
    }

    /// `ProjectBlobs(blobs, rotation, nontext_map_box, nontext_map)`
    fn project_blobs(
        &mut self,
        h: &Heap,
        blobs: ListId,
        rotation: FCoord,
        nontext_map_box: &TBox,
        nontext_map: &PBits,
    ) {
        let rects = self.blob_rects(h, blobs, rotation, nontext_map_box, nontext_map);
        self.add_rectangles_8bit(&rects);
    }

    /// The projection rectangles (scaled, inclusive: left, top, right, bottom) of `IncrementRectangle8Bit`
    /// for the blobs' spread boxes (`ProjectBlobs`). The boxes only read the blobs and the non-text map:
    /// computed in parallel.
    fn blob_rects(
        &self,
        h: &Heap,
        blobs: ListId,
        rotation: FCoord,
        nontext_map_box: &TBox,
        nontext_map: &PBits,
    ) -> Vec<(i32, i32, i32, i32)> {
        let ids = h.bbl.ids(blobs);
        let this: &TextlineProjection = self;
        let boxes = super::par::map(&ids, 64, |&b| {
            let mut bbox = h.bb[b as usize].bx;
            let mut middle = ICoord::new((bbox.l + bbox.r) / 2, (bbox.b + bbox.t) / 2);
            let mut spreading_horizontally = this.pad_blob_box(&h.bb, b, &mut bbox);
            bbox.rotate(rotation);
            middle.rotate(rotation);
            if rotation.x == 0.0 {
                spreading_horizontally = !spreading_horizontally;
            }
            bbox.intersect_with(nontext_map_box);
            truncate_box_to_miss_non_text(
                middle.x,
                middle.y,
                spreading_horizontally,
                nontext_map,
                &mut bbox,
            );
            bbox
        });
        boxes
            .into_iter()
            .filter(|b| b.area() > 0)
            .map(|b| {
                (
                    self.image_x_to_projection_x(b.l),
                    self.image_y_to_projection_y(b.t),
                    self.image_x_to_projection_x(b.r),
                    self.image_y_to_projection_y(b.b),
                )
            })
            .collect()
    }

    /// `IncrementRectangle8Bit` for all `rects` (inclusive pixel ranges): each pixel ends at
    /// min(255, value + number of covering rectangles).
    fn add_rectangles_8bit(&mut self, rects: &[(i32, i32, i32, i32)]) {
        let p = self.pix.as_mut().unwrap();
        let (w, hh) = (p.w.max(0) as usize, p.h.max(0) as usize);
        if w == 0 || hh == 0 || rects.is_empty() {
            return;
        }
        let s = w + 1;
        let mut diff = vec![0i32; s * (hh + 1)];
        for &(l, t, r, b) in rects {
            if l > r || t > b {
                continue;
            }
            let (l, t, r, b) = (l as usize, t as usize, r as usize + 1, b as usize + 1);
            diff[t * s + l] += 1;
            diff[t * s + r] -= 1;
            diff[b * s + l] -= 1;
            diff[b * s + r] += 1;
        }
        // 2D prefix sums: row-wise, then down the columns
        let mut above = vec![0i32; w];
        for y in 0..hh {
            let mut run = 0i32;
            let row = &diff[y * s..y * s + w];
            let out = &mut p.data[y * w..(y + 1) * w];
            for ((o, &d), a) in out.iter_mut().zip(row).zip(above.iter_mut()) {
                run += d;
                *a += run;
                *o = (*o as i32 + *a).min(255) as u8;
            }
        }
    }

    /// `PadBlobBox(blob, bbox)`: is the spreading horizontal
    fn pad_blob_box(&self, bb: &[BlobNBox], b: u32, bbox: &mut TBox) -> bool {
        let blob = &bb[b as usize];
        let mut pad_limit = self.scale_factor * K_MIN_LINE_SPACING_FACTOR;
        let mut xpad = 0;
        let mut ypad = 0;
        let mut padding_horizontally = false;
        let nb = |d: usize| blob.neighbours[d];
        if blob.uniquely_horizontal() {
            xpad = bbox.height() * K_ORIENTED_PAD_FACTOR;
            padding_horizontally = true;
            if (nb(BND_ABOVE) == NIL || bbox.y_gap(&bb[nb(BND_ABOVE) as usize].bx) > pad_limit)
                && (nb(BND_BELOW) == NIL || bbox.y_gap(&bb[nb(BND_BELOW) as usize].bx) > pad_limit)
            {
                ypad = self.scale_factor;
            }
        } else if blob.uniquely_vertical() {
            ypad = bbox.width() * K_ORIENTED_PAD_FACTOR;
            if (nb(BND_LEFT) == NIL || bbox.x_gap(&bb[nb(BND_LEFT) as usize].bx) > pad_limit)
                && (nb(BND_RIGHT) == NIL || bbox.x_gap(&bb[nb(BND_RIGHT) as usize].bx) > pad_limit)
            {
                xpad = self.scale_factor;
            }
        } else {
            if (nb(BND_ABOVE) != NIL && bb[nb(BND_ABOVE) as usize].neighbours[BND_BELOW] == b)
                || (nb(BND_BELOW) != NIL && bb[nb(BND_BELOW) as usize].neighbours[BND_ABOVE] == b)
            {
                ypad = bbox.width() * K_DEFAULT_PAD_FACTOR;
            }
            if (nb(BND_RIGHT) != NIL && bb[nb(BND_RIGHT) as usize].neighbours[BND_LEFT] == b)
                || (nb(BND_LEFT) != NIL && bb[nb(BND_LEFT) as usize].neighbours[BND_RIGHT] == b)
            {
                xpad = bbox.height() * K_DEFAULT_PAD_FACTOR;
                padding_horizontally = true;
            }
        }
        bbox.pad(xpad, ypad);
        pad_limit = self.scale_factor * K_MAX_TAB_STOP_OVERRUN;
        if bbox.l < blob.left_rule - pad_limit {
            bbox.set_left(blob.left_rule - pad_limit);
        }
        if bbox.r > blob.right_rule + pad_limit {
            bbox.set_right(blob.right_rule + pad_limit);
        }
        padding_horizontally
    }

    /// `TransformToPixCoords(denorm, pt)`
    fn transform_to_pix_coords(&self, denorm: Option<&Denorm>, pt: &mut TPoint) {
        if let Some(d) = denorm {
            *pt = denorm_pt(d, *pt);
        }
        pt.x = self.image_x_to_projection_x(pt.x) as i16 as i32;
        pt.y = self.image_y_to_projection_y(pt.y) as i16 as i32;
    }
    /// `TruncateToImageBounds(pt)`
    fn truncate_to_image_bounds(&self, pt: &mut TPoint) {
        pt.x = clip(pt.x, 0, self.pw() - 1) as i16 as i32;
        pt.y = clip(pt.y, 0, self.ph() - 1) as i16 as i32;
    }
    fn image_x_to_projection_x(&self, x: i32) -> i32 {
        clip((x - self.x_origin) / self.scale_factor, 0, self.pw() - 1)
    }
    fn image_y_to_projection_y(&self, y: i32) -> i32 {
        clip((self.y_origin - y) / self.scale_factor, 0, self.ph() - 1)
    }
}

/// `ClipToRange`
fn clip(x: i32, lo: i32, hi: i32) -> i32 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// `DenormTransform(nullptr, TPOINT)` (IntCastRounded -> int16)
fn denorm_pt(d: &Denorm, p: TPoint) -> TPoint {
    let r = d.denorm_transform(ICoord::new(p.x, p.y));
    TPoint::new(r.x, r.y)
}

#[allow(unused)]
fn _u(_: LBox) {}
