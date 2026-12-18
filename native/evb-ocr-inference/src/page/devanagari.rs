// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/devanagari_processing.cpp, src/ccstruct/ocrblock.cpp,
// src/ccstruct/werd.cpp
//   (C) Copyright 2008, Google Inc.
//   (C) Copyright 1991, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! devanagari_processing.cpp port: `ShiroRekhaSplitter` (splitting the Devanagari top line — shirorekha — for
//! the page layout) and the `RefreshWordBlobsFromNewBlobs` /
//! `WERD::ConstructWerdWithNewBlobs` in `Tesseract::PrepareForTessOCR` (ocrblock.cpp, werd.cpp): replacing the
//! layout's words' blobs with the blobs of the OCR image. Debug images were dropped.
#![allow(dead_code)]

use super::blobbox::Heap;
use super::elist::NIL;
use super::geom::TBox;
use super::lept::{self, LBox};
use super::outline::Bitmap;

/// `kUnspecifiedXheight`
const K_UNSPECIFIED_XHEIGHT: i32 = -1;
/// SplitStrategy
pub const NO_SPLIT: i32 = 0;
pub const MINIMAL_SPLIT: i32 = 1;
pub const MAXIMAL_SPLIT: i32 = 2;

/// `PixelHistogram::ConstructHorizontalCountHist` (pixCountPixelsByRow)
fn horizontal_count_hist(pix: &Bitmap) -> Vec<i32> {
    (0..pix.h)
        .map(|y| {
            pix.data[(y * pix.w) as usize..((y + 1) * pix.w) as usize]
                .iter()
                .filter(|&&v| v != 0)
                .count() as i32
        })
        .collect()
}

/// `PixelHistogram::ConstructVerticalCountHist`
fn vertical_count_hist(pix: &Bitmap) -> Vec<i32> {
    let mut hist = vec![0i32; pix.w as usize];
    for y in 0..pix.h {
        for x in 0..pix.w {
            if pix.get(x, y) {
                hist[x as usize] += 1;
            }
        }
    }
    hist
}

/// `GetShiroRekhaYExtents` -> (top, bottom, ylevel)
fn shiro_rekha_y_extents(word_pix: &Bitmap) -> (i32, i32, i32) {
    let hist = horizontal_count_hist(word_pix);
    // GetHistogramMaximum: first maximum
    let mut best = 0usize;
    for i in 0..hist.len() {
        if hist[i] > hist[best] {
            best = i;
        }
    }
    let topline_onpixel_count = if hist.is_empty() { 0 } else { hist[best] };
    let topline_ylevel = best as i32;
    let thresh = (topline_onpixel_count * 70) / 100;
    let mut ulimit = topline_ylevel;
    let mut llimit = topline_ylevel;
    while ulimit > 0 && hist[ulimit as usize] >= thresh {
        ulimit -= 1;
    }
    while llimit < word_pix.h && hist[llimit as usize] >= thresh {
        llimit += 1;
    }
    (ulimit, llimit, topline_ylevel)
}

/// `SplitWordShiroRekha(split_strategy, pix, xheight, word_left, word_top, regions_to_clear)`
fn split_word_shiro_rekha(
    split_strategy: i32,
    pix: &Bitmap,
    xheight: i32,
    word_left: i32,
    word_top: i32,
    regions: &mut Vec<LBox>,
) {
    if split_strategy == NO_SPLIT {
        return;
    }
    let (width, height) = (pix.w, pix.h);
    let (top, bottom, ylevel) = shiro_rekha_y_extents(pix);
    let stroke_width = bottom - top + 1;
    if ylevel > height / 2 {
        return;
    }
    if stroke_width > height / 3 {
        return;
    }
    let mut word_in_xheight = pix.clone();
    // boxCreate(0, top - sw/3, width, 5*sw/3) and boxSetGeometry(-1, y, -1, height - y)
    let mut box_to_clear = lept::box_create(0, top - stroke_width / 3, width, 5 * stroke_width / 3);
    if let Some(b) = box_to_clear {
        lept::clear_in_rect(&mut word_in_xheight, &b);
    }
    let mut leeway_to_keep = stroke_width * 3;
    if xheight != K_UNSPECIFIED_XHEIGHT {
        leeway_to_keep = xheight - stroke_width;
    }
    let y = bottom + leeway_to_keep;
    if let Some(b) = box_to_clear.as_mut() {
        b.y = y;
        b.h = height - y;
        lept::clear_in_rect(&mut word_in_xheight, b);
    }
    let mut hist = vertical_count_hist(&word_in_xheight);
    for v in hist.iter_mut() {
        *v = if *v <= stroke_width / 4 { 0 } else { 1 };
    }
    let mut i = 0;
    let mut cur_component_width = 0;
    while i < width {
        if hist[i as usize] == 0 {
            let mut j = 0;
            while i + j < width && hist[(i + j) as usize] == 0 {
                j += 1;
            }
            if j >= stroke_width / 2 && cur_component_width >= stroke_width / 2 {
                let minimal_split = split_strategy == MINIMAL_SPLIT;
                let split_width = if minimal_split { 1 } else { j };
                let split_left = if minimal_split {
                    i + (j / 2) - (split_width / 2)
                } else {
                    i
                };
                if (!minimal_split || (i != 0 && i + j != width))
                    && let Some(b) = lept::box_create(
                        word_left + split_left,
                        word_top + top - stroke_width / 3,
                        split_width,
                        5 * stroke_width / 3,
                    )
                {
                    regions.push(b);
                    cur_component_width = 0;
                }
            }
            i += j;
        } else {
            i += 1;
            cur_component_width += 1;
        }
    }
}

/// `GetXheightForCC(cc_bbox)`: x-height of the row of the component, if segmentation exists
fn xheight_for_cc(h: &Heap, blocks: Option<&[u32]>, img_h: i32, b: &LBox) -> i32 {
    let Some(blocks) = blocks else {
        return K_UNSPECIFIED_XHEIGHT;
    };
    let bbox = TBox::new(b.x, img_h - b.y - b.h - 1, b.x + b.w, img_h - b.y - 1);
    for &blk in blocks {
        for r in h.ocr.rowl.ids(h.ocr.blocks[blk as usize].rows) {
            let row = &h.ocr.rows[r as usize];
            if !row.bound_box.major_overlap(&bbox) {
                continue;
            }
            let box_middle = (0.5 * (bbox.l + bbox.r) as f64) as f32;
            let baseline = (row.base_line(box_middle) + 0.5) as i32;
            let test_box = TBox::new(
                (box_middle - row.xheight / 2.0) as i32,
                baseline,
                (box_middle + row.xheight / 2.0) as i32,
                (baseline as f32 + row.xheight) as i32,
            );
            if bbox.major_overlap(&test_box) {
                return row.xheight as i32;
            }
        }
    }
    K_UNSPECIFIED_XHEIGHT
}

/// `ShiroRekhaSplitter::Split`: split image (None if the strategy is NO_SPLIT). `seg`: in the OCR partition
/// the existing segmentation (`segmentation_block_list_`; for x-height), None in the page layout partition.
/// `perform_close_` is only used with `global_xheight_` and is never set (false).
pub fn split(orig: &Bitmap, strategy: i32, seg: Option<(&Heap, &[u32])>) -> Option<Bitmap> {
    if strategy == NO_SPLIT {
        return None;
    }
    let mut splitted = orig.clone();
    let mut regions: Vec<LBox> = Vec::new();
    for c in lept::conn_comp(orig, 8, false) {
        let b = c.bx;
        let Some(word_pix) = lept::clip_rectangle(orig, &b) else {
            continue;
        };
        let xheight = match seg {
            Some((h, blocks)) => xheight_for_cc(h, Some(blocks), orig.h, &b),
            None => K_UNSPECIFIED_XHEIGHT,
        };
        if xheight == K_UNSPECIFIED_XHEIGHT || (b.w > xheight / 3 && b.h > xheight / 2) {
            split_word_shiro_rekha(strategy, &word_pix, xheight, b.x, b.y, &mut regions);
        }
    }
    for r in &regions {
        lept::clear_in_rect(&mut splitted, r);
    }
    Some(splitted)
}

/// `Tesseract::PrepareForTessOCR`: if the page layout and OCR segmentation strategies differ, the words are
/// refreshed with the blobs of the OCR image (`pix_for_ocr`) (`extract_edges`, good blobs only)
/// (`RefreshWordBlobsFromNewBlobs`). `blocks`: SegmentPage's block list.
pub fn prepare_for_ocr(
    h: &mut Heap,
    blocks: &[u32],
    orig: &Bitmap,
    pageseg_strategy: i32,
    ocr_strategy: i32,
) {
    let split_for_ocr = split(orig, ocr_strategy, Some((h, blocks)));
    if pageseg_strategy == ocr_strategy {
        return;
    }
    let pix_for_ocr = split_for_ocr.as_ref().unwrap_or(orig);
    let ep = h.lp.edges;
    let (good, _bad) = super::outline::extract_edges_into_p(pix_for_ocr, &mut h.ols, &ep);
    let mut new_blobs: Vec<u32> = good.into_iter().map(|cb| h.add_cblob(cb)).collect();
    refresh_word_blobs_from_new_blobs(h, blocks, &mut new_blobs);
}

/// `RefreshWordBlobsFromNewBlobs(block_list, new_blobs, not_found_blobs)`
fn refresh_word_blobs_from_new_blobs(h: &mut Heap, blocks: &[u32], new_blobs: &mut Vec<u32>) {
    for &b in blocks {
        if !h.ocr.blocks[b as usize].is_text() {
            continue;
        }
        for r in h.ocr.rowl.ids(h.ocr.blocks[b as usize].rows) {
            for w in h.ocr.werdl.ids(h.ocr.rows[r as usize].words) {
                construct_werd_with_new_blobs(h, w, new_blobs);
            }
        }
    }
}

/// `WERD::ConstructWerdWithNewBlobs(all_blobs, orphan_blobs)`: if a new blob is found the word is updated in place
/// are refreshed (`WERD(blob_list, clone)`: flags and spaces are preserved, rejected blobs are dropped).
fn construct_werd_with_new_blobs(h: &mut Heap, w: u32, all_blobs: &mut Vec<u32>) {
    let cl = h.ocr.werds[w as usize].cblobs;
    let current = h.cbl.ids(cl);
    let mut new_werd_blobs: Vec<u32> = Vec::new();
    let mut not_found: Vec<u32> = Vec::new();
    for &wb in &current {
        let werd_blob_box = h.cblob_box(wb);
        let mut found = false;
        let mut k = 0;
        while k < all_blobs.len() {
            let a = all_blobs[k];
            let a_box = h.cblob_box(a);
            if werd_blob_box.contains(&a_box) || werd_blob_box.major_overlap(&a_box) {
                all_blobs.remove(k);
                new_werd_blobs.push(a);
                found = true;
            } else {
                k += 1;
            }
        }
        if !found {
            not_found.push(wb);
        }
    }
    // missing ones caused by the sub-segmentation (already accounted for) are deleted
    let mut kept_not_found = Vec::new();
    for &nf in &not_found {
        let nf_box = h.cblob_box(nf);
        let covered = new_werd_blobs.iter().any(|&a| {
            let a_box = h.cblob_box(a);
            (nf_box.major_overlap(&a_box) || a_box.major_overlap(&nf_box))
                && nf_box.y_overlap_fraction(&a_box) > 0.8
        });
        if !covered {
            kept_not_found.push(nf);
        }
    }
    h.cbl.clear(cl);
    if !new_werd_blobs.is_empty() {
        for a in new_werd_blobs {
            h.cbl.push_back(cl, a);
        }
        let rl = h.ocr.werds[w as usize].rej_cblobs;
        h.cbl.clear(rl);
    } else {
        for nf in kept_not_found {
            h.cbl.push_back(cl, nf);
        }
    }
    let _ = NIL;
}
