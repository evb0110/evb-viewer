// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/pageres.cpp, src/ccmain/control.cpp,
// src/ccmain/linerec.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
//   (C) Copyright 2013, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Page recognition: textord output (BLOCK/ROW/WERD) -> LSTM recognition units -> `result::Page`.
//!
//! Tesseract equivalents:
//! - `ROW_RES::ROW_RES(merge_similar_words=true)`: merging of words with similar size/spacing
//!   (combination WERD_RES; including the `copy_on` blob order),
//! - `LSTMRecognizeWord` cropping (baseline + ascender/descender expansion) and `GetRectImage` (padding 4,
//!   crop to the image), the whole image in PSM 8/13,
//! - `classify_word_and_language` (single language: LSTM words; multi language: `MultiSession::recognize_unit`),
//! - `PAGE_RES_IT::ReplaceCurrentWord`: bounds from the LSTM fake blobs (`ComputeBlobEnds`),
//!   word bound cropping (`ComputeWordBounds`), moving real blobs into words by x-middle
//!   (`MoveAndClipBlob`) and character boxes (BoxWord) — word and symbol boxes are in the original image
//!   coordinates (3.4),
//! - `CleanupSingleRowResult` (PSM 7-10, 13), deletion of empty / whitespace-only words,
//! - `DetectParagraphs` (see `paragraphs.rs`) and `PageIterator::BoundingBox` level boxes.
#![allow(dead_code)]

use super::blobbox::Heap;
use super::geom::TBox;
use super::ocr::{W_BOL, W_REP_CHAR};
use super::paragraphs::{self, ParaChar, ParaRow, ParaWord};
use crate::beam::Word;
use crate::error::Result;
use crate::image::ImageRef;
use crate::result;

/// pageres.cpp constants
const K_MAX_WORD_SIZE_RATIO: f64 = 1.25;
const K_MAX_LINE_SIZE_RATIO: f64 = 1.25;
const K_MAX_WORD_GAP_RATIO: f64 = 2.0;
/// `kImagePadding`
const IMAGE_PADDING: i32 = 4;

/// (x, y, w, h), top-down coordinates
pub type Rect = (usize, usize, usize, usize);

/// What the layout analysis knows about the word (WERD) behind a recognition unit. It matters when a language
/// recognizes nothing: the unit then becomes a fake word made of its blobs (`WERD_RES::SetupFake`), and that word
/// competes with the ones the other languages recognized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitWerd {
    /// number of blobs (`WERD::cblob_list`, without the rejected ones)
    pub blobs: usize,
    /// left and right edge of the box (`WERD::bounding_box`), in the coordinates of the image given for the unit
    pub left: i32,
    pub right: i32,
}

impl UnitWerd {
    /// For a crop that does not come from the layout analysis: a single blob that fills it.
    pub fn from_crop(crop: Rect) -> UnitWerd {
        UnitWerd {
            blobs: 1,
            left: crop.0 as i32,
            right: (crop.0 + crop.2) as i32,
        }
    }
}

/// A word produced from a recognition unit (the WERD_RES the LSTM produces in Tesseract).
#[derive(Clone, Debug)]
pub struct UnitWord {
    pub word: Word,
    /// code of the recognizing language
    pub lang: String,
    /// language id (for UnicharsetExt selection; 0 with a single language)
    pub lang_index: usize,
    /// fake blob x range per character (source image coordinates)
    pub blobs: Vec<(i32, i32)>,
    /// vertical bound of the fake blobs: the image box that recognized this word (Tesseract coordinates: bottom, top)
    pub line_bottom: i32,
    pub line_top: i32,
    /// recognition failed (SetupFake)
    pub failed: bool,
}

/// Recognizer for a recognition unit (WERD_RES): single-language `Session` or multi-language `MultiSession`.
pub trait UnitRecognizer {
    /// Page start (`recog_all_words`: the language order starts with the primary language)
    fn begin_page(&mut self) {}
    /// `classify_word_and_language` (pass 1). `crop`: GetRectImage box (x, y, w, h top-down);
    /// `whole_image`: the primary language's PSM is 8/13 (LSTMRecognizeWord recognizes the whole image).
    /// `werd`: the unit's word in the layout analysis.
    fn recognize_unit(
        &mut self,
        img: ImageRef<'_>,
        crop: Rect,
        whole_image: bool,
        werd: UnitWerd,
    ) -> Result<Vec<UnitWord>>;
    /// Recognizes several units together (each identical to `recognize_unit`; default: sequentially).
    /// Single-language recognizers implement this with a batched forward pass ([`crate::Session::recognize_batch`]).
    fn recognize_units(
        &mut self,
        items: &[(ImageRef<'_>, Rect, bool, UnitWerd)],
    ) -> Vec<Result<Vec<UnitWord>>> {
        items
            .iter()
            .map(|&(img, crop, whole, werd)| self.recognize_unit(img, crop, whole, werd))
            .collect()
    }
    /// Maximum size of a `recognize_units` group ([`crate::Engine::max_batch`])
    fn max_batch(&self) -> usize {
        1
    }
    /// Whether units are independent (single language: yes; multi language: `most_recently_used_` is carried from unit to unit)
    fn independent_units(&self) -> bool {
        true
    }
    /// unicharset for symbol text / features
    fn unicharset(&self, lang_index: usize) -> &crate::unichar::UnicharsetExt;
    /// Language code (`WordRecognitionLanguage`; empty in a single-language session)
    fn lang_code(&self, _lang_index: usize) -> String {
        String::new()
    }
    /// Page layout parameters (the primary language's configuration; secondary languages' segmentation strategies are the largest)
    fn layout_params(&self) -> super::lparams::LayoutParams {
        super::lparams::LayoutParams::default()
    }
}

/// Recognition unit within one line (WERD_RES after ROW_RES merging).
#[derive(Clone, Debug)]
struct Unit {
    block: u32,
    row: u32,
    /// source WERDs (several in a combination)
    words: Vec<u32>,
    combination: bool,
    /// WERD::bounding_box (including rejected blobs)
    werd_box: TBox,
    /// the word's C_BLOB boxes (list order) and rejected blob boxes
    blobs: Vec<TBox>,
    rej: Vec<TBox>,
    blanks: u8,
    bol: bool,
    /// LSTMRecognizeWord + GetRectImage box (Tesseract coordinates; null = cannot recognize)
    crop_box: TBox,
    /// GetRectImage: number of clockwise 90-degree rotations (from the block `re_rotation`) and the crop's
    /// equivalent in inner (textord) coordinates (the fake blob boxes are placed accordingly)
    rot: i32,
    internal_box: TBox,
    /// non-text block (image/line): `SetupForRecognition` -> `SetupFake`, not recognized
    nontext: bool,
}

impl Unit {
    /// The unit's word for the recognizer, in the coordinates of the image it is recognized from (a rotated crop has
    /// its own).
    fn werd(&self) -> UnitWerd {
        let x0 = if self.rot == 0 {
            0
        } else {
            self.internal_box.l
        };
        UnitWerd {
            blobs: self.blobs.len(),
            left: self.werd_box.l - x0,
            right: self.werd_box.r - x0,
        }
    }
}

/// Word after ReplaceCurrentWord
#[derive(Clone, Debug)]
struct OutWord {
    unit: usize,
    uw: UnitWord,
    /// moved real (or cropped fake) blob boxes
    cblobs: Vec<TBox>,
    /// character boxes (BoxWord)
    box_word: Vec<TBox>,
    blanks: u8,
    bol: bool,
    deleted: bool,
    /// `SetupFake` result (non-text block): certainty -1, TOP_CHOICE_PERM
    fake: bool,
}

/// `ROW_RES` merging + unit geometry
fn build_units(
    h: &mut Heap,
    blocks: &[u32],
    img_w: i32,
    img_h: i32,
    whole_image: bool,
) -> Vec<Unit> {
    let mut units = Vec::new();
    for &b in blocks {
        let rows = h.ocr.rowl.ids(h.ocr.blocks[b as usize].rows);
        for r in rows {
            let words = h.ocr.werdl.ids(h.ocr.rows[r as usize].words);
            if words.is_empty() {
                continue;
            }
            let row = h.ocr.rows[r as usize].clone();
            let line_height = row.xheight + row.ascrise - row.descdrop;
            let mut add_next_word = false;
            let mut union_box = TBox::NULL;
            let mut cur: Option<Unit> = None;
            let n = words.len();
            for i in 0..n {
                let w = words[i];
                let wbox = h.werd_box(w);
                if add_next_word {
                    // part_of_combo: combo->copy_on(word)
                    let u = cur.as_mut().expect("combo");
                    let (cb, rj) = word_blob_boxes(h, w);
                    let reversed = wbox.l < u.werd_box.l;
                    if reversed {
                        u.blobs.splice(0..0, cb);
                        if !rj.is_empty() {
                            u.rej.splice(0..0, rj);
                        }
                    } else {
                        u.blobs.extend(cb);
                        u.rej.extend(rj);
                    }
                    u.werd_box.add(&wbox);
                    u.words.push(w);
                } else {
                    union_box = wbox;
                    add_next_word = !h.ocr.werds[w as usize].flag(W_REP_CHAR)
                        && union_box.height() as f64 <= line_height as f64 * K_MAX_WORD_SIZE_RATIO;
                }
                let next = words[(i + 1) % n];
                if add_next_word && !h.ocr.werds[next as usize].flag(W_REP_CHAR) {
                    let next_box = h.werd_box(next);
                    let prev_right = union_box.r;
                    union_box.add(&next_box);
                    if next_box.height() as f64 > line_height as f64 * K_MAX_WORD_SIZE_RATIO
                        || union_box.height() as f64 > line_height as f64 * K_MAX_LINE_SIZE_RATIO
                        || next_box.l as f64
                            > prev_right as f64 + line_height as f64 * K_MAX_WORD_GAP_RATIO
                    {
                        add_next_word = false;
                    }
                }
                h.ocr.werds[next as usize].set_flag(super::ocr::W_FUZZY_NON, add_next_word);
                if add_next_word {
                    if cur.is_none()
                        || !cur.as_ref().unwrap().combination
                        || cur.as_ref().unwrap().words.last() != Some(&w)
                    {
                        // new combo: starts with a copy of this word
                        if let Some(u) = cur.take() {
                            units.push(u);
                        }
                        let (cb, rj) = word_blob_boxes(h, w);
                        let wd = &h.ocr.werds[w as usize];
                        cur = Some(Unit {
                            block: b,
                            row: r,
                            words: vec![w],
                            combination: true,
                            werd_box: wbox,
                            blobs: cb,
                            rej: rj,
                            blanks: wd.blanks,
                            bol: wd.flag(W_BOL),
                            crop_box: TBox::NULL,
                            rot: 0,
                            internal_box: TBox::NULL,
                            nontext: !h.ocr.blocks[b as usize].is_text(),
                        });
                    }
                } else if cur
                    .as_ref()
                    .is_some_and(|u| u.combination && u.words.last() == Some(&w))
                {
                    // combo ended with this word
                    units.push(cur.take().unwrap());
                } else {
                    if let Some(u) = cur.take() {
                        units.push(u);
                    }
                    let (cb, rj) = word_blob_boxes(h, w);
                    let wd = &h.ocr.werds[w as usize];
                    units.push(Unit {
                        block: b,
                        row: r,
                        words: vec![w],
                        combination: false,
                        werd_box: wbox,
                        blobs: cb,
                        rej: rj,
                        blanks: wd.blanks,
                        bol: wd.flag(W_BOL),
                        crop_box: TBox::NULL,
                        rot: 0,
                        internal_box: TBox::NULL,
                        nontext: !h.ocr.blocks[b as usize].is_text(),
                    });
                }
            }
            if let Some(u) = cur.take() {
                units.push(u);
            }
        }
    }
    // crop boxes
    for u in &mut units {
        let mut wb = u.werd_box;
        // PSM 8/13: the primary language recognizes the whole image (the recognizer decides via `whole_image`); secondary languages this box
        let _ = whole_image;
        {
            let row = &h.ocr.rows[u.row as usize];
            let baseline = row.base_line(((wb.l + wb.r) / 2) as f32);
            if baseline + row.descdrop < wb.b as f32 {
                wb.set_bottom((baseline + row.descdrop) as i32);
            }
            if baseline + row.xheight + row.ascrise > wb.t as f32 {
                wb.set_top((baseline + row.xheight + row.ascrise) as i32);
            }
        }
        // GetRectImage(word_box, block, kImagePadding)
        wb.pad(IMAGE_PADDING, IMAGE_PADDING);
        let blk = &h.ocr.blocks[u.block as usize];
        let rr = blk.re_rotation;
        let num_rotations = if rr.y > 0.0 {
            1
        } else if rr.x < 0.0 {
            2
        } else if rr.y < 0.0 {
            3
        } else {
            0
        };
        if blk.bx.major_overlap(&wb) {
            wb.rotate(rr);
        }
        let ib = TBox::new(0, 0, img_w, img_h);
        wb.intersect_with(&ib);
        u.crop_box = wb;
        u.rot = num_rotations;
        let mut internal = wb;
        if num_rotations > 0 && !wb.null_box() {
            internal.rotate(super::geom::FCoord::new(rr.x, -rr.y));
        }
        u.internal_box = internal;
    }
    units
}

/// The WERD's C_BLOB and rejected C_BLOB boxes (list order)
fn word_blob_boxes(h: &Heap, w: u32) -> (Vec<TBox>, Vec<TBox>) {
    let wd = &h.ocr.werds[w as usize];
    (
        h.cbl
            .ids(wd.cblobs)
            .into_iter()
            .map(|c| h.cblob_box(c))
            .collect(),
        h.cbl
            .ids(wd.rej_cblobs)
            .into_iter()
            .map(|c| h.cblob_box(c))
            .collect(),
    )
}

/// libc++ list sort with `C_BLOB::SortByXMiddle`
fn sort_by_x_middle(v: &mut [TBox]) {
    super::sort::sort(v, |a, b| a.x_middle() - b.x_middle() < 0);
}

/// `ComputeWordBounds`
fn compute_word_bounds(words: &[TBox], w: usize, prev_box: TBox, combo_parts: &[TBox]) -> TBox {
    const K_SIGNIFICANT_OVERLAP_FRACTION: i32 = 4;
    let mut clipped = TBox::NULL;
    let current = words[w];
    let next = if w + 1 < words.len() {
        words[w + 1]
    } else {
        TBox::NULL
    };
    for w_box in combo_parts {
        let height_limit = w_box.height().min(w_box.width() / 2);
        let width_limit = w_box.width() / K_SIGNIFICANT_OVERLAP_FRACTION;
        let min_sig = height_limit.max(width_limit);
        let overlap = w_box.intersection(&current).width();
        let prev_overlap = w_box.intersection(&prev_box).width();
        let next_overlap = w_box.intersection(&next).width();
        if overlap > min_sig {
            if prev_overlap > min_sig {
                clipped.set_left(current.l);
            } else if next_overlap > min_sig {
                clipped.set_right(current.r);
            } else {
                clipped.add(w_box);
            }
        }
    }
    if clipped.height() <= 0 {
        clipped.set_top(current.t);
        clipped.set_bottom(current.b);
    }
    if clipped.width() <= 0 {
        clipped = current;
    }
    clipped
}

/// `MoveAndClipBlob`: if the box is not inside clip_box, the cropped fake blob box
fn move_and_clip(b: TBox, clip: &TBox) -> TBox {
    if clip.contains(&b) {
        return b;
    }
    let left = b.l.clamp(clip.l, clip.r - 1);
    let right = b.r.clamp(clip.l + 1, clip.r);
    let top = b.t.clamp(clip.b + 1, clip.t);
    let bottom = b.b.clamp(clip.b, clip.t - 1);
    TBox::new(left, bottom, right, top)
}

/// Fake blob boxes (InitializeWord)
fn fake_boxes(uw: &UnitWord) -> Vec<TBox> {
    uw.blobs
        .iter()
        .map(|&(l, r)| {
            TBox::from_pts(
                super::geom::ICoord::new(l, uw.line_top),
                super::geom::ICoord::new(r, uw.line_bottom),
            )
        })
        .collect()
}

/// `PAGE_RES_IT::ReplaceCurrentWord` (boxes)
fn replace_current_word(h: &Heap, unit_idx: usize, u: &Unit, words: Vec<UnitWord>) -> Vec<OutWord> {
    let n = words.len();
    if n == 0 {
        return vec![];
    }
    let mut src = u.blobs.clone();
    sort_by_x_middle(&mut src);
    let mut rej = u.rej.clone();
    sort_by_x_middle(&mut rej);
    let (mut si, mut ri) = (0usize, 0usize);
    let fakes: Vec<Vec<TBox>> = words.iter().map(fake_boxes).collect();
    let word_boxes: Vec<TBox> = fakes
        .iter()
        .map(|f| f.iter().fold(TBox::NULL, |a, b| a.union(b)))
        .collect();
    let combo_parts: Vec<TBox> = if u.combination {
        u.words.iter().map(|&w| h.werd_box(w)).collect()
    } else {
        vec![]
    };
    let mut clip_box = TBox::NULL;
    let mut out = Vec::with_capacity(n);
    for (w, uw) in words.into_iter().enumerate() {
        clip_box = compute_word_bounds(&word_boxes, w, clip_box, &combo_parts);
        // ComputeBlobEnds (one blob per character: best_state = 1)
        let f = &fakes[w];
        let mut blob_ends = Vec::with_capacity(f.len());
        for i in 0..f.len() {
            let mut end = i32::MAX;
            let next_left = if i + 1 < f.len() {
                Some(f[i + 1].l)
            } else if w + 1 < n {
                fakes[w + 1].first().map(|b| b.l)
            } else {
                None
            };
            if let Some(nl) = next_left {
                end = (f[i].r + nl) / 2;
            }
            blob_ends.push(end.clamp(clip_box.l, clip_box.r));
        }
        if let Some(last) = blob_ends.last_mut() {
            *last = clip_box.r;
        }
        let mut cblobs = Vec::new();
        let mut box_word = Vec::with_capacity(f.len());
        for (i, &end_x) in blob_ends.iter().enumerate() {
            let mut bb = TBox::NULL;
            while si < src.len() && src[si].x_middle() < end_x {
                let m = move_and_clip(src[si], &clip_box);
                cblobs.push(m);
                bb.add(&m);
                si += 1;
            }
            while ri < rej.len() && rej[ri].x_middle() < end_x {
                let m = move_and_clip(rej[ri], &clip_box);
                cblobs.push(m);
                bb.add(&m);
                ri += 1;
            }
            if bb.null_box() {
                let m = move_and_clip(f[i], &clip_box);
                cblobs.push(m);
                bb = m;
            }
            box_word.push(bb);
        }
        let (blanks, bol) = if w == 0 {
            if u.bol {
                (uw.word.leading_space as u8, true)
            } else {
                (u.blanks, false)
            }
        } else {
            (uw.word.leading_space as u8, false)
        };
        out.push(OutWord {
            unit: unit_idx,
            uw,
            cblobs,
            box_word,
            blanks,
            bol,
            deleted: false,
            fake: false,
        });
    }
    out
}

/// `WERD_RES::SetupFake` + `FakeClassifyWord` (non-text block word): UNICHAR_SPACE for each blob,
/// certainty -1 (BLOB_CHOICE default), rating 10, TOP_CHOICE_PERM; the boxes are the blob boxes.
fn fake_word<R: UnitRecognizer>(unit_idx: usize, u: &Unit, rec: &R) -> OutWord {
    let n = u.blobs.len();
    let word = Word {
        text: " ".repeat(n),
        unichar_ids: vec![crate::beam::UNICHAR_SPACE; n],
        certs: vec![-1.0; n],
        ratings: vec![10.0; n],
        permuter: 2,
        space_certainty: 0.0,
        leading_space: false,
        start_x: 0,
        end_x: 0,
        ctc_choices: vec![],
        segmented_timesteps: vec![],
        timesteps: vec![],
    };
    let uw = UnitWord {
        word,
        lang: rec.lang_code(0),
        lang_index: 0,
        blobs: vec![],
        line_bottom: 0,
        line_top: 0,
        failed: true,
    };
    OutWord {
        unit: unit_idx,
        uw,
        cblobs: u.blobs.clone(),
        box_word: u.blobs.clone(),
        blanks: u.blanks,
        bol: u.bol,
        deleted: false,
        fake: true,
    }
}

/// Page recognition result + intermediate info
pub struct PageRecognition {
    pub page: result::Page,
}

/// Page result from the blocks after Textord. `img`: recognition image (original); `pageseg_mode`:
/// Tesseract PSM; `threads`: number of threads for independent units (the result is identical to a sequential run).
pub fn recognize_blocks<R: UnitRecognizer + Send>(
    h: &mut Heap,
    blocks: &[u32],
    img: ImageRef<'_>,
    pageseg_mode: i32,
    recs: &mut [R],
) -> Result<Vec<result::Block>> {
    use super::textord::psm;
    let (w, hgt) = (img.width() as i32, img.height() as i32);
    let whole = pageseg_mode == psm::SINGLE_WORD || pageseg_mode == psm::RAW_LINE;
    // edge margins (TextordPage end: compute_row_margins)
    let margins = compute_margins(h, blocks);
    let units = build_units(h, blocks, w, hgt, whole);
    let crops: Vec<Option<Crop>> = units
        .iter()
        .map(|u| {
            let b = u.crop_box;
            if b.null_box() || u.nontext {
                None
            } else {
                Some(Crop {
                    rect: (
                        b.l as usize,
                        (hgt - b.t) as usize,
                        b.width() as usize,
                        b.height() as usize,
                    ),
                    rot: u.rot,
                    internal: u.internal_box,
                    werd: u.werd(),
                })
            }
        })
        .collect();
    let results = recognize_all(img, &crops, whole, recs)?;
    // ReplaceCurrentWord
    let mut outs: Vec<OutWord> = Vec::new();
    for (ui, (u, ws)) in units.iter().zip(results).enumerate() {
        if u.nontext {
            outs.push(fake_word(ui, u, recs.first().expect("recognizer")));
            continue;
        }
        let ws: Vec<UnitWord> = ws.into_iter().filter(|x| !x.failed).collect();
        outs.extend(replace_current_word(h, ui, u, ws));
    }
    // CleanupSingleRowResult (PSM 7-10, 13)
    if !psm::line_find_enabled(pageseg_mode) && !psm::sparse(pageseg_mode) {
        cleanup_single_row(&units, &mut outs);
    }
    // empty / whitespace-only words (those in non-text blocks stay)
    for o in &mut outs {
        if o.uw.word.text.is_empty()
            || (o.uw.word.text.chars().all(|c| c == ' ') && !units[o.unit].nontext)
        {
            o.deleted = true;
        }
    }
    Ok(assemble(
        h,
        blocks,
        &units,
        &outs,
        &margins,
        recs.first().expect("recognizer"),
    ))
}

/// Recognition unit crop: image rectangle, rotation count, inner coordinate box, word
#[derive(Clone, Copy, Debug)]
struct Crop {
    rect: Rect,
    rot: i32,
    internal: TBox,
    werd: UnitWerd,
}

/// `pixRotateOrth(pix, quads)`: `quads` x 90 degrees clockwise
fn rotate_orth(p: &crate::netinput::Pix, quads: i32) -> crate::netinput::Pix {
    use crate::netinput::{Pix, Rgb};
    let (w, h) = (p.w(), p.h());
    let (ch, src): (usize, &[u8]) = match p {
        Pix::Gray(g) => (1, &g.data),
        Pix::Rgb(c) => (3, &c.data),
    };
    let (nw, nh) = if quads % 2 == 1 { (h, w) } else { (w, h) };
    let mut data = vec![0u8; nw * nh * ch];
    for y in 0..nh {
        for x in 0..nw {
            // destination (x, y) <- source
            let (sx, sy) = match quads {
                1 => (y, h - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            let d = (y * nw + x) * ch;
            let s = (sy * w + sx) * ch;
            data[d..d + ch].copy_from_slice(&src[s..s + ch]);
        }
    }
    match p {
        Pix::Gray(_) => Pix::Gray(crate::Gray { w: nw, h: nh, data }),
        Pix::Rgb(_) => Pix::Rgb(Rgb { w: nw, h: nh, data }),
    }
}

/// Recognizes a single unit (in a rotated crop the words are moved to inner coordinates)
fn recognize_crop<R: UnitRecognizer>(
    r: &mut R,
    img: ImageRef<'_>,
    c: &Crop,
    whole: bool,
) -> Result<Vec<UnitWord>> {
    if c.rot == 0 {
        return r.recognize_unit(img, c.rect, whole, c.werd);
    }
    let p = rotate_orth(&img.crop_pix(c.rect.0, c.rect.1, c.rect.2, c.rect.3), c.rot);
    let (pw, ph) = (p.w(), p.h());
    let mut ws = r.recognize_unit((&p).into(), (0, 0, pw, ph), false, c.werd)?;
    for w in &mut ws {
        for b in &mut w.blobs {
            b.0 += c.internal.l;
            b.1 += c.internal.l;
        }
        w.line_bottom += c.internal.b;
        w.line_top += c.internal.b;
    }
    Ok(ws)
}

/// Recognizes unit groups: rotated crops are rotated first, the group is recognized together with
/// [`UnitRecognizer::recognize_units`], the words are moved to inner coordinates (same as `recognize_crop`).
fn recognize_group<R: UnitRecognizer>(
    r: &mut R,
    img: ImageRef<'_>,
    crops: &[Option<Crop>],
    whole: bool,
) -> Vec<Result<Vec<UnitWord>>> {
    let rotated: Vec<Option<crate::netinput::Pix>> = crops
        .iter()
        .map(|c| {
            c.as_ref()
                .filter(|c| c.rot != 0)
                .map(|c| rotate_orth(&img.crop_pix(c.rect.0, c.rect.1, c.rect.2, c.rect.3), c.rot))
        })
        .collect();
    let mut items = Vec::with_capacity(crops.len());
    for (c, p) in crops.iter().zip(&rotated) {
        match (c, p) {
            (Some(c), Some(p)) => {
                items.push((ImageRef::from(p), (0, 0, p.w(), p.h()), false, c.werd));
            }
            (Some(c), None) => items.push((img, c.rect, whole, c.werd)),
            (None, _) => {}
        }
    }
    let mut res = r.recognize_units(&items).into_iter();
    crops
        .iter()
        .map(|c| match c {
            None => Ok(vec![]),
            Some(c) => {
                let mut ws = res.next().expect("unit result")?;
                if c.rot != 0 {
                    for w in &mut ws {
                        for b in &mut w.blobs {
                            b.0 += c.internal.l;
                            b.1 += c.internal.l;
                        }
                        w.line_bottom += c.internal.b;
                        w.line_top += c.internal.b;
                    }
                }
                Ok(ws)
            }
        })
        .collect()
}

/// Recognizes units: if independent, distributes them to threads in groups (one recognizer per thread;
/// the group is run forward together), otherwise sequentially. The result is independent of the grouping and the thread count.
fn recognize_all<R: UnitRecognizer + Send>(
    img: ImageRef<'_>,
    crops: &[Option<Crop>],
    whole: bool,
    recs: &mut [R],
) -> Result<Vec<Vec<UnitWord>>> {
    for r in recs.iter_mut() {
        r.begin_page();
    }
    let n = crops.len();
    if !recs[0].independent_units() {
        // State is carried across units (multi-language `most_recently_used_`), so keep a single
        // thread while batching LSTM forward passes within each chunk.
        let chunk = crate::engine::batch_chunk(n, 1, recs[0].max_batch());
        let r = &mut recs[0];
        let mut out = Vec::with_capacity(n);
        for g in crops.chunks(chunk) {
            for res in recognize_group(r, img, g, whole) {
                out.push(res?);
            }
        }
        return Ok(out);
    }
    let threads = recs.len().min(n.max(1));
    let max_batch = recs[0].max_batch().max(1);
    let chunk = crate::engine::batch_chunk(n, threads, max_batch);
    if threads <= 1 {
        let r = &mut recs[0];
        let mut out = Vec::with_capacity(n);
        for g in crops.chunks(chunk) {
            for res in recognize_group(r, img, g, whole) {
                out.push(res?);
            }
        }
        return Ok(out);
    }
    // LPT (longest-processing-time first) bin-packing by estimated scaled width so all workers
    // finish together and similar-width lines are batched inside each worker's `max_batch` chunks.
    let mut active: Vec<(usize, u64)> = crops
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            c.as_ref().map(|c| {
                let (w, h) = if c.rot & 1 == 1 {
                    (c.rect.3, c.rect.2)
                } else {
                    (c.rect.2, c.rect.3)
                };
                let est = ((w as u64).saturating_mul(48) / (h as u64).max(1)).max(1);
                (i, est)
            })
        })
        .collect();
    if active.is_empty() {
        return Ok(vec![Vec::new(); n]);
    }
    active.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let workers = threads.min(active.len());
    let mut loads = vec![0u64; workers];
    let mut buckets: Vec<Vec<usize>> = (0..workers).map(|_| Vec::new()).collect();
    for (idx, weight) in active {
        let mut best_w = 0;
        for w in 1..workers {
            if loads[w] < loads[best_w] {
                best_w = w;
            }
        }
        buckets[best_w].push(idx);
        loads[best_w] = loads[best_w].saturating_add(weight);
    }
    use std::sync::Mutex;
    type Slot<'a, R> = Mutex<(&'a mut R, Vec<(usize, Result<Vec<UnitWord>>)>)>;
    let slots: Vec<Slot<'_, R>> = recs[..workers]
        .iter_mut()
        .map(|r| Mutex::new((r, Vec::new())))
        .collect();
    super::par::run(workers, |k| {
        let mut g = slots[k].lock().unwrap_or_else(|e| e.into_inner());
        let (r, done) = &mut *g;
        let bucket = &buckets[k];
        let mut group_crops: Vec<Option<Crop>> = Vec::with_capacity(max_batch.min(bucket.len()));
        for idxs in bucket.chunks(max_batch) {
            group_crops.clear();
            group_crops.extend(idxs.iter().map(|&i| crops[i]));
            let rs = super::par::with_threads(1, || recognize_group(*r, img, &group_crops, whole));
            done.extend(idxs.iter().copied().zip(rs));
        }
    });
    let parts = slots
        .into_iter()
        .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()).1);
    let mut out: Vec<Option<Vec<UnitWord>>> = (0..n).map(|_| None).collect();
    for (i, r) in parts.flatten() {
        out[i] = Some(r?);
    }
    Ok(out.into_iter().map(|o| o.unwrap_or_default()).collect())
}

/// `Textord::CleanupSingleRowResult`: the line with the highest mean confidence stays.
fn cleanup_single_row(units: &[Unit], outs: &mut [OutWord]) {
    let mut rows: Vec<u32> = Vec::new();
    for o in outs.iter() {
        let r = units[o.unit].row;
        if rows.last() != Some(&r) {
            rows.push(r);
        }
    }
    if rows.len() <= 1 {
        return;
    }
    let (mut best_row, mut best_conf) = (u32::MAX, 0f32);
    for &r in &rows {
        let ws: Vec<&OutWord> = outs.iter().filter(|o| units[o.unit].row == r).collect();
        let mut total = 0f32;
        for o in &ws {
            total += o.uw.word.scaled_certainty();
        }
        let mean = total / ws.len() as f32;
        if best_row == u32::MAX || best_conf < mean {
            best_row = r;
            best_conf = mean;
        }
    }
    for o in outs.iter_mut() {
        if units[o.unit].row != best_row {
            o.deleted = true;
        }
    }
}

/// `BLOCK::compute_row_margins` for each block: row -> (lmargin, rmargin, drop_cap)
fn compute_margins(h: &Heap, blocks: &[u32]) -> std::collections::HashMap<u32, (i32, i32, bool)> {
    let mut m = std::collections::HashMap::new();
    for &b in blocks {
        let blk = &h.ocr.blocks[b as usize];
        let rows = h.ocr.rowl.ids(blk.rows);
        let mrows: Vec<paragraphs::MarginRow> = rows
            .iter()
            .map(|&r| {
                let row = &h.ocr.rows[r as usize];
                let bb = row.bound_box;
                let first_word = h.ocr.werdl.first(row.words);
                let first_word_blobs = if first_word == u32::MAX {
                    vec![]
                } else {
                    h.cbl
                        .ids(h.ocr.werds[first_word as usize].cblobs)
                        .into_iter()
                        .map(|c| h.cblob_box(c))
                        .collect()
                };
                paragraphs::MarginRow {
                    bbox: bb,
                    base_at_left: row.base_line(bb.l as f32),
                    base_at_right: row.base_line(bb.r as f32),
                    xheight: row.xheight,
                    space: row.spacing,
                    first_word_blobs,
                }
            })
            .collect();
        let poly: Option<Vec<super::geom::ICoord>> = blk.poly.as_ref().map(|p| p.pts.clone());
        let res = paragraphs::compute_row_margins(blk.bx, poly.as_deref(), &mrows);
        for (r, v) in rows.into_iter().zip(res) {
            m.insert(r, v);
        }
    }
    m
}

/// Result box from a Tesseract-coordinate box (PageIterator::BoundingBox crop)
fn to_bbox(b: &TBox, w: i32, h: i32) -> result::BBox {
    let left = b.l.clamp(0, w);
    let top = (h - b.t).clamp(0, h);
    let right = b.r.clamp(left, w);
    let bottom = (h - b.b).clamp(top, h);
    result::BBox {
        left,
        top,
        right,
        bottom,
    }
}

/// WERD restricted_bounding_box(false, false)
fn restricted_box(cblobs: &TBox, rej: &[TBox]) -> TBox {
    let mut bx = *cblobs;
    let (bottom, top) = (bx.b, bx.t);
    for d in rej {
        if d.b <= top && d.t >= bottom {
            bx.add(d);
        }
    }
    bx
}

/// Result tree
fn assemble<R: UnitRecognizer>(
    h: &Heap,
    blocks: &[u32],
    units: &[Unit],
    outs: &[OutWord],
    margins: &std::collections::HashMap<u32, (i32, i32, bool)>,
    rec: &R,
) -> Vec<result::Block> {
    let (iw, ih) = (h.page_tr.x, h.page_tr.y);
    let mut out_blocks = Vec::new();
    for &b in blocks {
        let blk = &h.ocr.blocks[b as usize];
        let rows = h.ocr.rowl.ids(blk.rows);
        // PageIterator: the boxes and baseline ends are rotated back into the image with the block `re_rotation`
        // (except symbol boxes: box_word stays in inner coordinates)
        let rr = blk.re_rotation;
        let identity = rr.x == 1.0 && rr.y == 0.0;
        let rot = |b: &TBox| -> TBox {
            let mut x = *b;
            if !identity {
                x.rotate(rr);
            }
            x
        };
        let rpt = |x: i32, y: i32| -> (i32, i32) {
            let mut p = super::geom::ICoord::new(x, y);
            if !identity {
                p.rotate(rr);
            }
            (p.x, p.y)
        };
        // line boxes: ROW word list (combinations: original words; others: new words)
        let mut row_rbox: std::collections::HashMap<u32, TBox> = std::collections::HashMap::new();
        for &r in &rows {
            let mut bx = TBox::NULL;
            for (ui, u) in units.iter().enumerate() {
                if u.row != r {
                    continue;
                }
                if u.combination {
                    for &w in &u.words {
                        let (cb, rj) = word_blob_boxes(h, w);
                        let tb = cb.iter().fold(TBox::NULL, |a, x| a.union(x));
                        bx.add(&restricted_box(&tb, &rj));
                    }
                } else {
                    for o in outs.iter().filter(|o| o.unit == ui && !o.deleted) {
                        bx.add(&o.cblobs.iter().fold(TBox::NULL, |a, x| a.union(x)));
                    }
                    // unrecognizable (SetupFake) or undeleted single words stay in the ROW: word box
                    if !outs.iter().any(|o| o.unit == ui) {
                        let tb = u.blobs.iter().fold(TBox::NULL, |a, x| a.union(x));
                        // the SetupFake word is deleted (empty best_choice): also removed from the ROW
                        let _ = tb;
                    }
                }
            }
            row_rbox.insert(r, bx);
        }
        // block box: the restricted boxes of all lines
        let mut block_box = TBox::NULL;
        for &r in &rows {
            if let Some(bx) = row_rbox.get(&r) {
                block_box.add(bx);
            }
        }
        // lines with a word remaining (page order)
        let mut line_rows: Vec<(u32, Vec<&OutWord>)> = Vec::new();
        for &r in &rows {
            let ws: Vec<&OutWord> = outs
                .iter()
                .filter(|o| !o.deleted && units[o.unit].row == r)
                .collect();
            if !ws.is_empty() {
                line_rows.push((r, ws));
            }
        }
        if line_rows.is_empty() {
            continue;
        }
        // paragraphs
        let para_rows: Vec<ParaRow> = line_rows
            .iter()
            .map(|(r, ws)| {
                let row = &h.ocr.rows[*r as usize];
                let (lm, rm, dc) = margins.get(r).copied().unwrap_or((0, 0, false));
                ParaRow {
                    lmargin: lm,
                    rmargin: rm,
                    space: row.spacing,
                    xheight: row.xheight,
                    has_drop_cap: dc,
                    words: ws
                        .iter()
                        .map(|o| {
                            let us = rec.unicharset(o.uw.lang_index);
                            ParaWord {
                                bbox: o.cblobs.iter().fold(TBox::NULL, |a, x| a.union(x)),
                                text: o.uw.word.text.clone(),
                                chars: o
                                    .uw
                                    .word
                                    .unichar_ids
                                    .iter()
                                    .map(|&id| para_char(us, id))
                                    .collect(),
                                rep_char: false,
                            }
                        })
                        .collect(),
                }
            })
            .collect();
        let (row_para, paras) = paragraphs::detect_paragraphs_block(&para_rows, !blk.is_text());
        let mut out_paras: Vec<result::Paragraph> = (0..paras.len().max(1))
            .map(|_| result::Paragraph {
                ltr: true,
                ..Default::default()
            })
            .collect();
        for (li, (r, ws)) in line_rows.iter().enumerate() {
            let row = &h.ocr.rows[*r as usize];
            let rbox = row_rbox.get(r).copied().unwrap_or(TBox::NULL);
            let lb = to_bbox(&rot(&rbox), iw, ih);
            let rb = row.bound_box;
            let bl_l = rpt(rb.l, (row.base_line(rb.l as f32) + 0.5) as i16 as i32);
            let bl_r = rpt(rb.r, (row.base_line(rb.r as f32) + 0.5) as i16 as i32);
            let (x1, y1, x2, y2) = (bl_l.0, ih - bl_l.1, bl_r.0, ih - bl_r.1);
            let slope = if x2 != x1 {
                (y2 - y1) as f32 / (x2 - x1) as f32
            } else {
                0.0
            };
            let mut line = result::TextLine {
                bbox: lb,
                baseline_slope: slope,
                baseline_offset: y1 as f32 - slope * x1 as f32,
                x_height: row.xheight,
                ascender: row.ascrise,
                descender: row.descdrop,
                words: Vec::new(),
                baseline: Some([x1, y1, x2, y2]),
            };
            for o in ws {
                let us = rec.unicharset(o.uw.lang_index);
                let wbox = o.cblobs.iter().fold(TBox::NULL, |a, x| a.union(x));
                let mut symbols = Vec::with_capacity(o.box_word.len());
                for (i, sb) in o.box_word.iter().enumerate() {
                    let id = o.uw.word.unichar_ids.get(i).copied().unwrap_or(0);
                    let cert = o.uw.word.certs.get(i).copied().unwrap_or(0.0);
                    let choices =
                        o.uw.word
                            .ctc_choices
                            .get(i + o.uw.word.leading_space as usize)
                            .cloned()
                            .unwrap_or_default();
                    let mut sym = result::SymbolResult {
                        bbox: to_bbox(sb, iw, ih),
                        text: us.id_to_unichar_ext(id).to_string(),
                        choices,
                        // WERD_RES::SymbolDirection: unicharset direction
                        direction: Some(us.direction(id) as u8),
                        // in LSTM script_pos_pass does not run (legacy only): SP_NORMAL
                        script_pos: result::ScriptPos::Normal,
                        ..Default::default()
                    };
                    sym.set_certainty(cert);
                    symbols.push(sym);
                }
                // PageIterator::Baseline(RIL_WORD): line baseline to the left/right of the word box
                let wl = rpt(wbox.l, (row.base_line(wbox.l as f32) + 0.5) as i16 as i32);
                let wr = rpt(wbox.r, (row.base_line(wbox.r as f32) + 0.5) as i16 as i32);
                let mut wres = result::WordResult {
                    bbox: to_bbox(&rot(&wbox), iw, ih),
                    text: o.uw.word.text.clone(),
                    lang: o.uw.lang.clone(),
                    permuter: o.uw.word.permuter,
                    symbols,
                    baseline: Some([wl.0, ih - wl.1, wr.0, ih - wr.1]),
                    // WERD::space(): ReplaceCurrentWord (first word: the input word's space, if BOL then LSTM leading_space)
                    blanks_before: o.blanks as i32,
                    font: None,
                    small_caps: false,
                    lstm_choices: o.uw.word.ctc_choices.clone(),
                    lstm_timesteps: o.uw.word.segmented_timesteps.clone(),
                    ..Default::default()
                };
                // best_choice->certainty() (after SearchWords scaling; -1 in a fake word)
                if o.fake {
                    wres.set_certainty(o.uw.word.certainty());
                } else {
                    wres.certainty = o.uw.word.scaled_certainty();
                    wres.confidence = o.uw.word.confidence();
                }
                line.words.push(wres);
            }
            let pi = row_para.get(li).copied().unwrap_or(0);
            out_paras[pi].lines.push(line);
            let _ = &paras;
        }
        // paragraph boxes: union of the lines' (textord) bound_box (`PageIterator::BoundingBoxInternal`
        // RIL_PARA; since 5.5.4 (#4632) no longer seeded with the current row's restricted box)
        for (pi, p) in out_paras.iter_mut().enumerate() {
            // PageIterator::ParagraphInfo: defaults if there is no model
            if let Some(po) = paras.get(pi)
                && let Some(m) = &po.model
            {
                p.justification = match m.justification {
                    1 => result::Justification::Left,
                    2 => result::Justification::Center,
                    3 => result::Justification::Right,
                    _ => result::Justification::Unknown,
                };
                p.is_list_item = po.is_list_item;
                p.is_crown = po.is_very_first_or_continuation;
                p.first_line_indent = m.first_indent - m.body_indent;
            }
            let mut bx = TBox::NULL;
            for (li, (r, _)) in line_rows.iter().enumerate() {
                if row_para.get(li).copied().unwrap_or(0) != pi {
                    continue;
                }
                bx = bx.bounding_union(&h.ocr.rows[*r as usize].bound_box);
            }
            p.bbox = to_bbox(&rot(&bx), iw, ih);
        }
        out_paras.retain(|p| !p.lines.is_empty());
        let kind = match blk.poly.as_ref().map(|p| p.kind) {
            None => result::BlockKind::FlowingText,
            Some(k) => poly_kind(k),
        };
        let (orientation, writing_direction, textline_order, deskew_angle) = block_orientation(blk);
        out_blocks.push(result::Block {
            bbox: to_bbox(&rot(&block_box), iw, ih),
            kind,
            paragraphs: out_paras,
            orientation,
            writing_direction,
            textline_order,
            deskew_angle,
        });
    }
    out_blocks
}

/// `PageIterator::Orientation(&orientation, &writing_direction, &textline_order, &deskew_angle)`
fn block_orientation(
    blk: &super::ocr::Block,
) -> (
    result::Orientation,
    result::WritingDirection,
    result::TextlineOrder,
    f32,
) {
    let mut up = super::geom::FCoord::new(0.0, 1.0);
    up.unrotate(blk.classify_rotation);
    up.rotate(blk.re_rotation);
    let orientation = if up.x == 0.0 {
        if up.y > 0.0 {
            result::Orientation::PageUp
        } else {
            result::Orientation::PageDown
        }
    } else if up.x > 0.0 {
        result::Orientation::PageRight
    } else {
        result::Orientation::PageLeft
    };
    let vertical = blk.classify_rotation.x == 0.0;
    let writing_direction = if vertical {
        result::WritingDirection::TopToBottom
    } else if blk.right_to_left {
        result::WritingDirection::RightToLeft
    } else {
        result::WritingDirection::LeftToRight
    };
    let textline_order = if vertical {
        result::TextlineOrder::RightToLeft
    } else {
        result::TextlineOrder::TopToBottom
    };
    (
        orientation,
        writing_direction,
        textline_order,
        -blk.skew.angle(),
    )
}

/// PSM 2 (`PSM_AUTO_ONLY`, layout analysis only): blocks without recognition — box (the union of the word
/// boxes, rotated like PageIterator), type and orientation info; no paragraphs.
pub fn layout_blocks(h: &Heap, blocks: &[u32]) -> Vec<result::Block> {
    let (iw, ih) = (h.page_tr.x, h.page_tr.y);
    let mut out = Vec::new();
    for &b in blocks {
        let blk = &h.ocr.blocks[b as usize];
        let mut bx = TBox::NULL;
        for r in h.ocr.rowl.ids(blk.rows) {
            for w in h.ocr.werdl.ids(h.ocr.rows[r as usize].words) {
                bx.add(&h.werd_restricted_box(w, false, false));
            }
        }
        let rr = blk.re_rotation;
        if !(rr.x == 1.0 && rr.y == 0.0) {
            bx.rotate(rr);
        }
        let kind = match blk.poly.as_ref().map(|p| p.kind) {
            None => result::BlockKind::FlowingText,
            Some(k) => poly_kind(k),
        };
        let (orientation, writing_direction, textline_order, deskew_angle) = block_orientation(blk);
        out.push(result::Block {
            bbox: to_bbox(&bx, iw, ih),
            kind,
            paragraphs: Vec::new(),
            orientation,
            writing_direction,
            textline_order,
            deskew_angle,
        });
    }
    out
}

fn poly_kind(k: super::ocr::PolyType) -> result::BlockKind {
    use super::ocr::PolyType as P;
    match k {
        P::FlowingText => result::BlockKind::FlowingText,
        P::HeadingText => result::BlockKind::HeadingText,
        P::PulloutText => result::BlockKind::PullOutText,
        P::Equation => result::BlockKind::Equation,
        P::InlineEquation => result::BlockKind::InlineEquation,
        P::Table => result::BlockKind::Table,
        P::VerticalText => result::BlockKind::VerticalText,
        P::CaptionText => result::BlockKind::Caption,
        P::FlowingImage => result::BlockKind::Image,
        P::HeadingImage => result::BlockKind::HeadingImage,
        P::PulloutImage => result::BlockKind::PullOutImage,
        P::HorzLine => result::BlockKind::Line,
        P::VertLine => result::BlockKind::VertLine,
        P::Noise => result::BlockKind::Noise,
        _ => result::BlockKind::Unknown,
    }
}

/// `UNICHARSET::major_right_to_left` (Tesseract::right_to_left(): BLOCK::right_to_left)
pub fn major_right_to_left(us: &crate::unichar::UnicharsetExt) -> bool {
    let (mut ltr, mut rtl) = (0, 0);
    for id in 0..us.len() as i32 {
        let d = us.direction(id);
        if d == 0 {
            ltr += 1;
        }
        if d == 1 || d == 13 || d == 5 {
            rtl += 1;
        }
    }
    rtl > ltr
}

fn para_char(us: &crate::unichar::UnicharsetExt, id: i32) -> ParaChar {
    let s = us.id_to_unichar_ext(id);
    let illegal = id < 0 || id as usize >= us.len();
    ParaChar {
        first_uni: s.chars().next().map_or(0, |c| c as i32),
        is_alpha: us.is_alpha(id),
        is_digit: us.is_digit(id),
        is_punct: us.is_punctuation(id),
        is_upper: us.is_upper(id),
        direction: us.direction(id),
        illegal,
    }
}

/// Recognition unit for the line API ([`crate::Session::recognize_line`], `MultiSession::recognize_line`):
/// `LSTMRecognizeWord` + `GetRectImage` cropping and `ReplaceCurrentWord` space info.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineUnit {
    /// (x, y, w, h), top-down
    pub crop: Rect,
    /// the value of the unit's (first word's) `WERD::space()`
    pub blanks: u8,
    /// beginning of line (`W_BOL`)
    pub bol: bool,
    /// the unit's word in the layout analysis
    pub werd: UnitWerd,
}

/// Recognition units of a single-line image with the Tesseract layout (`SegmentPage` + `TextordPage`, Otsu thresholding):
/// the same `ROW_RES` merging and crops as the page path (`recognize_page`).
/// `pageseg_mode` is usually 7; `lp`: the primary language's layout parameters.
pub fn line_units(
    img: ImageRef<'_>,
    pageseg_mode: i32,
    lp: &super::lparams::LayoutParams,
) -> Vec<LineUnit> {
    let (w, hh) = (img.width() as i32, img.height() as i32);
    if w <= 0 || hh <= 0 {
        return Vec::new();
    }
    let dpi = super::thresh::effective_dpi(0, 0);
    let bin = super::thresh::threshold_ref(img, dpi, &super::thresh::ThresholdParams::default());
    let (mut h, blocks) = super::api::segment_page(&bin, dpi, pageseg_mode, false, lp);
    let units = build_units(&mut h, &blocks, w, hh, false);
    units
        .iter()
        .filter(|u| !u.crop_box.null_box() && !u.nontext && u.rot == 0)
        .map(|u| {
            let b = u.crop_box;
            LineUnit {
                crop: (
                    b.l as usize,
                    (hh - b.t) as usize,
                    b.width() as usize,
                    b.height() as usize,
                ),
                blanks: u.blanks,
                bol: u.bol,
                werd: u.werd(),
            }
        })
        .collect()
}
