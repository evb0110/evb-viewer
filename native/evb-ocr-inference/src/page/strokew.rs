// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/tordmain.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/seedfill.c
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, sections 1 and 2.

//! `SetBlobStrokeWidth` (tordmain.cpp) and Leptonica `pixDistanceFunction(pix, 4, 8, L_BOUNDARY_BG)`.
#![allow(dead_code)]

use super::blobbox::Heap;
use super::geom::{Stats, TBox};
use super::outline::Bitmap;

/// `pixDistanceFunction(pixs, 4, 8, L_BOUNDARY_BG)`: 4-connected distance, 8 bit (saturates at 254).
/// Edge pixels (first/last row/column) stay 1 if foreground.
pub fn distance_function_4_8(pix: &Bitmap) -> Vec<u8> {
    let (w, h) = (pix.w as usize, pix.h as usize);
    let mut d: Vec<u8> = pix.data.iter().map(|&v| (v != 0) as u8).collect();
    distance_in_place(&mut d, w, h, w);
    d
}

fn distance_in_place(d: &mut [u8], w: usize, h: usize, stride: usize) {
    if w < 3 || h < 3 {
        return;
    }
    let (imax, jmax) = (h as i64 - 1, w as i64 - 1);
    let mut i = 1i64;
    while i < imax {
        let row = i as usize * stride;
        let mut j = 1i64;
        while j < jmax {
            let ju = j as usize;
            if d[row + ju] > 0 {
                let v2 = d[row - stride + ju] as i32;
                let v4 = d[row + ju - 1] as i32;
                let m = v2.min(v4).min(254);
                d[row + ju] = (m + 1) as u8;
            }
            j += 1;
        }
        i += 1;
    }
    let mut i = imax - 1;
    while i > 0 {
        let row = i as usize * stride;
        let mut j = jmax - 1;
        while j > 0 {
            let ju = j as usize;
            let val = d[row + ju] as i32;
            if val > 0 {
                let v7 = d[row + stride + ju] as i32;
                let v5 = d[row + ju + 1] as i32;
                let m = (v5.min(v7) + 1).min(val);
                d[row + ju] = m as u8;
            }
            j -= 1;
        }
        i -= 1;
    }
}

/// `SetBlobStrokeWidth(pix, blob)`
pub fn set_blob_stroke_width(h: &mut Heap, pix: &Bitmap, blob: u32) {
    let (hw, vw) = blob_stroke_width(h.bb[blob as usize].bx, pix);
    let b = &mut h.bb[blob as usize];
    b.horz_stroke_width = hw;
    b.vert_stroke_width = vw;
}

/// The computing part of `SetBlobStrokeWidth`: (horz_stroke_width, vert_stroke_width) of a blob with box
/// `bx` on the image `pix`. Pure function of (box, image) -> blobs can be evaluated in parallel.
pub fn blob_stroke_width(bx: TBox, pix: &Bitmap) -> (f32, f32) {
    let (width, height) = (bx.width(), bx.height());
    // pixClipRectangle(pix, (left, H - top, w, h)): cropped to the image
    let (x0, y0) = (bx.l, pix.h - bx.t);
    let cx0 = x0.max(0);
    let cy0 = y0.max(0);
    let cx1 = (x0 + width).min(pix.w);
    let cy1 = (y0 + height).min(pix.h);
    let (cw, ch) = ((cx1 - cx0).max(0), (cy1 - cy0).max(0));
    // Tesseract scans with the box dimensions (width/height); if the crop falls outside the bounds, 0 is read
    // (pixGetPixel fails). `pd`: the values with a zero border of 1 pixel, (width + 2) x (height + 2), so that
    // every neighbour read (x-1..=x+1, y-1..=y+1) is a plain load; the reads are identical to the bounds-checked ones.
    let pw = (width.max(0) + 2) as usize;
    let mut pd = vec![0u8; pw * (height.max(0) + 2) as usize];
    let (rw, rh) = (
        cw.min(width).max(0) as usize,
        ch.min(height).max(0) as usize,
    );
    if rw > 0 {
        for y in 0..rh {
            let src = (cy0 as usize + y) * pix.w as usize + cx0 as usize;
            let dst = (y + 1) * pw + 1;
            for (pixel, &ink) in pd[dst..dst + rw].iter_mut().zip(&pix.data[src..src + rw]) {
                *pixel = u8::from(ink != 0);
            }
        }
        distance_in_place(&mut pd[pw + 1..], rw, rh, pw);
    }
    let get = |x: i32, y: i32| -> i32 { pd[(y + 1) as usize * pw + (x + 1) as usize] as i32 };
    let mut h_stats = Stats::new(0, width);
    for y in 0..height {
        let mut prev_pixel = 0;
        let mut pixel = get(0, y);
        for x in 1..width {
            let next_pixel = get(x, y);
            if prev_pixel < pixel
                && (y == 0 || pixel == get(x - 1, y - 1))
                && (y == height - 1 || pixel == get(x - 1, y + 1))
            {
                if pixel > next_pixel {
                    h_stats.add(pixel * 2 - 1, 1);
                } else if pixel == next_pixel && x + 1 < width && pixel > get(x + 1, y) {
                    h_stats.add(pixel * 2, 1);
                }
            }
            prev_pixel = pixel;
            pixel = next_pixel;
        }
    }
    let mut v_stats = Stats::new(0, height);
    for x in 0..width {
        let mut prev_pixel = 0;
        let mut pixel = get(x, 0);
        for y in 1..height {
            let next_pixel = get(x, y);
            if prev_pixel < pixel
                && (x == 0 || pixel == get(x - 1, y - 1))
                && (x == width - 1 || pixel == get(x + 1, y - 1))
            {
                if pixel > next_pixel {
                    v_stats.add(pixel * 2 - 1, 1);
                } else if pixel == next_pixel && y + 1 < height && pixel > get(x, y + 1) {
                    v_stats.add(pixel * 2, 1);
                }
            }
            prev_pixel = pixel;
            pixel = next_pixel;
        }
    }
    if h_stats.get_total() >= (width + height) / 4 {
        let hw = h_stats.ile(0.5) as f32;
        (
            hw,
            if v_stats.get_total() >= (width + height) / 4 {
                v_stats.ile(0.5) as f32
            } else {
                0.0
            },
        )
    } else if v_stats.get_total() >= (width + height) / 4
        || v_stats.get_total() > h_stats.get_total()
    {
        (0.0, v_stats.ile(0.5) as f32)
    } else {
        (
            if h_stats.get_total() > 2 {
                h_stats.ile(0.5) as f32
            } else {
                0.0
            },
            0.0,
        )
    }
}
