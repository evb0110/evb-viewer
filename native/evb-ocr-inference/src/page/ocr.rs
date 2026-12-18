// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/ocrblock.cpp, src/ccstruct/ocrrow.cpp,
// src/ccstruct/werd.cpp
//   (C) Copyright 1991, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! ocrblock / ocrrow / werd port: BLOCK, ROW, WERD (textord output; recognition runs on these).
#![allow(dead_code)]

use super::blobbox::Heap;
use super::elist::{EIt, Links, ListId, NIL};
use super::geom::{FCoord, QSpline, TBox};

/// Tesseract PolyBlockType (same subset and order used)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum PolyType {
    #[default]
    Unknown,
    FlowingText,
    HeadingText,
    PulloutText,
    Equation,
    InlineEquation,
    Table,
    VerticalText,
    CaptionText,
    FlowingImage,
    HeadingImage,
    PulloutImage,
    HorzLine,
    VertLine,
    Noise,
}
impl PolyType {
    /// `PTIsTextType`
    pub fn is_text(self) -> bool {
        matches!(
            self,
            PolyType::FlowingText
                | PolyType::HeadingText
                | PolyType::PulloutText
                | PolyType::Table
                | PolyType::VerticalText
                | PolyType::CaptionText
                | PolyType::InlineEquation
        )
    }
    pub fn is_image(self) -> bool {
        matches!(
            self,
            PolyType::FlowingImage | PolyType::HeadingImage | PolyType::PulloutImage
        )
    }
    pub fn is_line(self) -> bool {
        matches!(self, PolyType::HorzLine | PolyType::VertLine)
    }
}

/// POLY_BLOCK (polygon: vertex points + type)
#[derive(Clone, Debug)]
pub struct PolyBlock {
    pub pts: Vec<super::geom::ICoord>,
    pub kind: PolyType,
    pub bx: TBox,
}

/// BLOCK (+PDBLK)
#[derive(Clone, Debug)]
pub struct Block {
    pub bx: TBox,
    pub poly: Option<PolyBlock>,
    /// ROW list (Heap::ocr_rowl)
    pub rows: ListId,
    /// C_BLOB lists (Heap::cbl)
    pub blob_list: ListId,
    pub reject_blobs: ListId,
    pub re_rotation: FCoord,
    pub classify_rotation: FCoord,
    pub skew: FCoord,
    pub xheight: i32,
    pub cell_over_xheight: f32,
    pub right_to_left: bool,
    pub proportional: bool,
    pub kerning: i32,
    pub spacing: i32,
    pub pitch: i32,
    pub median_size: (i32, i32),
    /// page reading-order index (ColumnFinder)
    pub index: i32,
}

impl Block {
    pub fn is_text(&self) -> bool {
        self.poly.as_ref().is_none_or(|p| p.kind.is_text())
    }
}

/// ROW
#[derive(Clone, Debug)]
pub struct Row {
    pub kerning: i32,
    pub spacing: i32,
    pub xheight: f32,
    pub ascrise: f32,
    pub descdrop: f32,
    pub bodysize: f32,
    pub baseline: QSpline,
    pub bound_box: TBox,
    /// WERD list (Heap::werdl, ELIST2)
    pub words: ListId,
    pub has_drop_cap: bool,
    pub lmargin: i32,
    pub rmargin: i32,
    /// paragraph id (NIL = none)
    pub para: u32,
}

impl Row {
    pub fn base_line(&self, x: f32) -> f32 {
        self.baseline.y(x as f64) as f32
    }
}

pub const W_SEGMENTED: u32 = 0;
pub const W_ITALIC: u32 = 1;
pub const W_BOLD: u32 = 2;
pub const W_BOL: u32 = 3;
pub const W_EOL: u32 = 4;
pub const W_NORMALIZED: u32 = 5;
pub const W_SCRIPT_HAS_XHEIGHT: u32 = 6;
pub const W_SCRIPT_IS_LATIN: u32 = 7;
pub const W_DONT_CHOP: u32 = 8;
pub const W_REP_CHAR: u32 = 9;
pub const W_FUZZY_SP: u32 = 10;
pub const W_FUZZY_NON: u32 = 11;
pub const W_INVERSE: u32 = 12;

/// WERD
#[derive(Clone, Debug)]
pub struct Werd {
    pub blanks: u8,
    pub flags: u32,
    /// C_BLOB lists (Heap::cbl)
    pub cblobs: ListId,
    pub rej_cblobs: ListId,
}

impl Werd {
    pub fn flag(&self, f: u32) -> bool {
        self.flags & (1 << f) != 0
    }
    pub fn set_flag(&mut self, f: u32, v: bool) {
        if v {
            self.flags |= 1 << f;
        } else {
            self.flags &= !(1 << f);
        }
    }
}

/// Arenas for textord output (BLOCK/ROW/WERD); held inside `Heap`.
#[derive(Clone, Debug, Default)]
pub struct OcrStore {
    pub blocks: Vec<Block>,
    pub blockl: Links,
    pub rows: Vec<Row>,
    pub rowl: Links,
    pub werds: Vec<Werd>,
    pub werdl: Links,
}

impl OcrStore {
    pub fn new() -> OcrStore {
        OcrStore {
            blocks: Vec::new(),
            blockl: Links::new(false),
            rows: Vec::new(),
            rowl: Links::new(false),
            werds: Vec::new(),
            werdl: Links::new(true),
        }
    }
}

impl Heap {
    /// `new BLOCK("", true, 0, 0, left, bottom, right, top)`
    pub fn new_block(&mut self, bx: TBox) -> u32 {
        let rows = self.ocr.rowl.new_list();
        let blob_list = self.cbl.new_list();
        let reject_blobs = self.cbl.new_list();
        self.ocr.blocks.push(Block {
            bx,
            poly: None,
            rows,
            blob_list,
            reject_blobs,
            re_rotation: FCoord::new(1.0, 0.0),
            classify_rotation: FCoord::new(1.0, 0.0),
            skew: FCoord::new(1.0, 0.0),
            xheight: 0,
            cell_over_xheight: 2.0,
            right_to_left: false,
            proportional: true,
            kerning: 0,
            spacing: 0,
            pitch: 0,
            median_size: (0, 0),
            index: 0,
        });
        self.ocr.blockl.add_elem()
    }

    /// `ROW(TO_ROW*, kern, space)`
    pub fn new_ocr_row_from(&mut self, to_row: u32, kern: i32, space: i32) -> u32 {
        let tr = &self.rows[to_row as usize];
        let r = Row {
            kerning: kern,
            spacing: space,
            xheight: tr.xheight,
            ascrise: tr.ascrise,
            descdrop: tr.descdrop,
            bodysize: tr.body_size,
            baseline: tr.baseline.clone(),
            bound_box: TBox::NULL,
            words: NIL,
            has_drop_cap: false,
            lmargin: 0,
            rmargin: 0,
            para: NIL,
        };
        self.push_ocr_row(r)
    }
    pub fn push_ocr_row(&mut self, mut r: Row) -> u32 {
        r.words = self.ocr.werdl.new_list();
        self.ocr.rows.push(r);
        self.ocr.rowl.add_elem()
    }

    /// `WERD(C_BLOB_LIST*, blank_count, text)`: the `blobs` list is emptied.
    pub fn new_werd(&mut self, blobs: ListId, blank_count: u8) -> u32 {
        let cblobs = self.cbl.new_list();
        let rej = self.cbl.new_list();
        let mut w = Werd {
            blanks: blank_count,
            flags: 0,
            cblobs,
            rej_cblobs: rej,
        };
        {
            let mut start_it = EIt::new(&self.cbl, cblobs);
            start_it.add_list_after(&mut self.cbl, blobs);
        }
        let mut start_it = EIt::new(&self.cbl, cblobs);
        if !start_it.empty(&self.cbl) {
            let mut rej_it = EIt::new(&self.cbl, rej);
            let (mut inv_vote, mut non_inv_vote) = (0, 0);
            start_it.mark_cycle_pt();
            while !start_it.cycled_list(&self.cbl) {
                let cb = start_it.data();
                let ols = self.cblob_outlines(cb);
                let blob_inverted = self.ols.get(ols[0]).inverse;
                let reject_blob = ols
                    .iter()
                    .any(|&o| self.ols.get(o).inverse != blob_inverted);
                if reject_blob {
                    let e = start_it.extract(&mut self.cbl);
                    rej_it.add_after_then_move(&mut self.cbl, e);
                } else if blob_inverted {
                    inv_vote += 1;
                } else {
                    non_inv_vote += 1;
                }
                start_it.forward(&self.cbl);
            }
            w.set_flag(W_INVERSE, inv_vote > non_inv_vote);
            let mut start_it = EIt::new(&self.cbl, cblobs);
            if !start_it.empty(&self.cbl) {
                start_it.mark_cycle_pt();
                while !start_it.cycled_list(&self.cbl) {
                    let cb = start_it.data();
                    let first = self.ols.links.first(self.cblobs[cb as usize].outlines);
                    if self.ols.get(first).inverse != w.flag(W_INVERSE) {
                        let e = start_it.extract(&mut self.cbl);
                        rej_it.add_after_then_move(&mut self.cbl, e);
                    }
                    start_it.forward(&self.cbl);
                }
            }
        }
        self.ocr.werds.push(w);
        self.ocr.werdl.add_elem()
    }

    /// `WERD::true_bounding_box`
    pub fn werd_true_box(&self, w: u32) -> TBox {
        let mut bx = TBox::NULL;
        for c in self.cbl.ids(self.ocr.werds[w as usize].cblobs) {
            bx.add(&self.cblob_box(c));
        }
        bx
    }
    /// `WERD::restricted_bounding_box`
    pub fn werd_restricted_box(&self, w: u32, upper_dots: bool, lower_dots: bool) -> TBox {
        let mut bx = self.werd_true_box(w);
        let (bottom, top) = (bx.b, bx.t);
        for c in self.cbl.ids(self.ocr.werds[w as usize].rej_cblobs) {
            let d = self.cblob_box(c);
            if (upper_dots || d.b <= top) && (lower_dots || d.t >= bottom) {
                bx.add(&d);
            }
        }
        bx
    }
    /// `WERD::bounding_box`
    pub fn werd_box(&self, w: u32) -> TBox {
        self.werd_restricted_box(w, true, true)
    }

    /// `ROW::recalc_bounding_box`
    pub fn recalc_row_box(&mut self, r: u32) {
        let wl = self.ocr.rows[r as usize].words;
        let mut it = EIt::new(&self.ocr.werdl, wl);
        if !it.empty(&self.ocr.werdl) {
            let mut prev_left = self.werd_box(it.data()).l;
            it.forward(&self.ocr.werdl);
            while !it.at_first(&self.ocr.werdl) {
                let left = self.werd_box(it.data()).l;
                if left < prev_left {
                    it.move_to_first(&self.ocr.werdl);
                    // word_comparator: left edge difference
                    let lefts: std::collections::HashMap<u32, i32> = self
                        .ocr
                        .werdl
                        .ids(wl)
                        .into_iter()
                        .map(|w| (w, self.werd_box(w).l))
                        .collect();
                    it.sort(&mut self.ocr.werdl, |a, b| lefts[&a] - lefts[&b]);
                    break;
                }
                prev_left = left;
                it.forward(&self.ocr.werdl);
            }
        }
        let mut bb = TBox::NULL;
        let mut it = EIt::new(&self.ocr.werdl, wl);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.ocr.werdl) {
            let w = it.data();
            let first = it.at_first(&self.ocr.werdl);
            let last = it.at_last(&self.ocr.werdl);
            self.ocr.werds[w as usize].set_flag(W_BOL, first);
            self.ocr.werds[w as usize].set_flag(W_EOL, last);
            bb.add(&self.werd_box(w));
            it.forward(&self.ocr.werdl);
        }
        self.ocr.rows[r as usize].bound_box = bb;
    }

    /// `WERD::CleanNoise`
    pub fn werd_clean_noise(&mut self, w: u32, size_threshold: f32) {
        let (cbl, rej) = (
            self.ocr.werds[w as usize].cblobs,
            self.ocr.werds[w as usize].rej_cblobs,
        );
        let mut blob_it = EIt::new(&self.cbl, cbl);
        let mut rej_it = EIt::new(&self.cbl, rej);
        blob_it.mark_cycle_pt();
        while !blob_it.cycled_list(&self.cbl) {
            let blob = blob_it.data();
            let ol_list = self.cblobs[blob as usize].outlines;
            let mut ol_it = EIt::new(&self.ols.links, ol_list);
            ol_it.mark_cycle_pt();
            while !ol_it.cycled_list(&self.ols.links) {
                let o = ol_it.data();
                let b = self.ols.get(o).bx;
                let size = if b.width() > b.height() {
                    b.width()
                } else {
                    b.height()
                };
                if (size as f32) < size_threshold {
                    let o = ol_it.extract(&mut self.ols.links);
                    let nb = self.ols.blob_from_outline(o);
                    let id = self.add_cblob(nb);
                    rej_it.add_after_then_move(&mut self.cbl, id);
                }
                ol_it.forward(&self.ols.links);
            }
            if self.ols.links.empty(ol_list) {
                blob_it.extract(&mut self.cbl);
            }
            blob_it.forward(&self.cbl);
        }
    }
}
