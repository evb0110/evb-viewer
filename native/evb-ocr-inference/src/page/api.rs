// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/api/baseapi.cpp, src/ccmain/pagesegmain.cpp
//   (C) Copyright 2006, Google Inc.
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Page recognition API: [`PageOptions`], `Session::recognize_page`, `Engine::recognize_page`
//! (threaded) and the multi-language [`recognize_page_multi`].
//!
//! Flow (Tesseract `TessBaseAPI::Recognize`): thresholding (`thresholding_method`) -> `SegmentPage`
//! (single block or AutoPageSeg depending on PSM) -> `TextordPage` -> `recog_all_words` (LSTM) ->
//! `DetectParagraphs` -> `result::Page`.
use super::outline::Bitmap;
use super::recog::{self, Rect, UnitRecognizer, UnitWerd, UnitWord};
use super::textord::psm;
use super::thresh::{self, ThresholdParams};
use crate::engine::{Engine, Options, Session};
use crate::error::{Error, Result};
use crate::image::ImageRef;
use crate::multilang::{MultiEngine, MultiSession};
use crate::result;

/// Page recognition options.
#[derive(Clone, Debug)]
pub struct PageOptions {
    /// Tesseract `PageSegMode` (0-13). Unsupported ones give `Error::Unsupported`.
    pub psm: i32,
    /// `thresholding_method` and its parameters
    pub threshold: ThresholdParams,
    /// Resolution of the image file (dpi; 0 = unknown)
    pub source_dpi: i32,
    /// `user_defined_dpi` (0 = none)
    pub user_dpi: i32,
    /// Line recognition options (`invert_threshold`, dictionary, `lstm_choice_mode`, limits). `tight_crop`
    /// is ignored (page layout determines the word boxes).
    pub line: Options,
    /// Number of recognition threads (in a single language units are parallel; the result is identical to a sequential run).
    pub threads: usize,
    /// Page layout parameters the language configuration can change (tosp_*, Devanagari headline
    /// split). `None`: the recognizer's base-language parameters (`Engine::params` / `MultiEngine`; for
    /// sub-languages the largest split strategy is taken).
    pub layout: Option<super::lparams::LayoutParams>,
    /// PSM 1/12 orientation and script detection context (`None`: no OSD; PSM 1/12 behaves like 3/11)
    pub osd: Option<std::sync::Arc<crate::osd::OsdCtx>>,
    /// Collector for the layout analysis `tprintf` messages (`None`: silent); see `LayoutParams::messages`.
    pub messages: Option<super::lparams::Messages>,
    /// Input file name (Tesseract `SetInputName`; `ProcessPage` sets it to the page's file name). If set
    /// and non-empty, in the modes without column finding (every PSM except 1-3) a UNLV zone file
    /// `<name up to its last '.'>.uzn` that exists replaces block finding (see [`super::uzn`]).
    pub input_name: Option<String>,
}

impl Default for PageOptions {
    fn default() -> Self {
        PageOptions {
            psm: psm::SINGLE_BLOCK,
            threshold: ThresholdParams::default(),
            source_dpi: 0,
            user_dpi: 0,
            line: Options::default(),
            threads: 1,
            layout: None,
            osd: None,
            messages: None,
            input_name: None,
        }
    }
}

impl PageOptions {
    /// From Tesseract parameters (`tessedit_pageseg_mode`, `thresholding_*`, `user_defined_dpi`,
    /// line options).
    pub fn from_params(p: &crate::params::Params, source_dpi: i32) -> PageOptions {
        let threshold = ThresholdParams {
            method: thresh::ThresholdMethod::from_i32(p.int("thresholding_method"))
                .unwrap_or(thresh::ThresholdMethod::Otsu),
            window_size: p.double("thresholding_window_size"),
            kfactor: p.double("thresholding_kfactor"),
            tile_size: p.double("thresholding_tile_size"),
            smooth_kernel_size: p.double("thresholding_smooth_kernel_size"),
            score_fraction: p.double("thresholding_score_fraction"),
            binary_input: false,
        };
        PageOptions {
            psm: p.int("tessedit_pageseg_mode"),
            threshold,
            source_dpi,
            user_dpi: p.int("user_defined_dpi"),
            line: p.line_options(),
            threads: 1,
            layout: None,
            osd: None,
            messages: None,
            input_name: None,
        }
    }
}

/// Single-language recognizer: `Session` + line options.
pub struct SessionUnits<'a, 'e> {
    pub s: &'a mut Session<'e>,
    pub opt: Options,
    pub engine: &'e Engine,
}

impl UnitRecognizer for SessionUnits<'_, '_> {
    fn recognize_unit(
        &mut self,
        img: ImageRef<'_>,
        crop: Rect,
        whole_image: bool,
        _werd: UnitWerd,
    ) -> Result<Vec<UnitWord>> {
        let (w, h) = (img.width(), img.height());
        let crop = if whole_image { (0, 0, w, h) } else { crop };
        let opt = Options {
            tight_crop: false,
            ..self.opt.clone()
        };
        let r = if crop == (0, 0, w, h) {
            self.s.recognize_line_raw(img, &opt)
        } else {
            let p = img.crop_pix(crop.0, crop.1, crop.2, crop.3);
            self.s.recognize_line_raw(&p, &opt)
        };
        self.unit_words(r, crop, h)
    }
    fn recognize_units(
        &mut self,
        items: &[(ImageRef<'_>, Rect, bool, UnitWerd)],
    ) -> Vec<Result<Vec<UnitWord>>> {
        let opt = Options {
            tight_crop: false,
            ..self.opt.clone()
        };
        let crops: Vec<Rect> = items
            .iter()
            .map(|&(img, c, whole, _)| {
                if whole {
                    (0, 0, img.width(), img.height())
                } else {
                    c
                }
            })
            .collect();
        let owned: Vec<Option<crate::netinput::Pix>> = items
            .iter()
            .zip(&crops)
            .map(|(&(img, ..), &c)| {
                (c != (0, 0, img.width(), img.height())).then(|| img.crop_pix(c.0, c.1, c.2, c.3))
            })
            .collect();
        let refs: Vec<ImageRef<'_>> = items
            .iter()
            .zip(&owned)
            .map(|(&(img, ..), o)| o.as_ref().map_or(img, ImageRef::from))
            .collect();
        let rs = self.s.recognize_batch_raw(&refs, &opt);
        rs.into_iter()
            .zip(crops)
            .zip(items)
            .map(|((r, c), &(img, ..))| self.unit_words(r, c, img.height()))
            .collect()
    }
    fn max_batch(&self) -> usize {
        self.engine.max_batch()
    }
    fn unicharset(&self, _lang_index: usize) -> &crate::unichar::UnicharsetExt {
        &self.engine.us
    }
    fn layout_params(&self) -> super::lparams::LayoutParams {
        super::lparams::LayoutParams::from_params(&self.engine.params)
    }
}

impl SessionUnits<'_, '_> {
    /// Unit words from a line result ("Image too small to scale" -> no words, SetupFake)
    fn unit_words(
        &self,
        r: Result<crate::engine::LineOutput>,
        crop: Rect,
        h: usize,
    ) -> Result<Vec<UnitWord>> {
        let r = match r {
            Ok(r) => r,
            Err(Error::ImageTooSmall { .. }) => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        let Some(part) = r.parts.first() else {
            return Ok(vec![]);
        };
        Ok(lstm_words(self.engine, &part.raw, crop, h as i32, "", 0))
    }
}

/// `ExtractBestPathAsWords` / `InitializeWord`: words and fake blob x ranges from a raw line result.
pub(crate) fn lstm_words(
    e: &Engine,
    raw: &crate::beam::LineResult,
    crop: Rect,
    img_h: i32,
    lang: &str,
    lang_index: usize,
) -> Vec<UnitWord> {
    let m = &e.model;
    let (cx, ch) = (crop.0, crop.3);
    let th = if m.input_height() == 0 {
        ch.min(48)
    } else {
        m.input_height()
    };
    let im_factor = th as f32 / ch as f32;
    let sf = m.x_scale_factor() as f32 / im_factor;
    let (ids, cb) = (&raw.unichar_ids, &raw.character_boundaries);
    let tbox_x = |v: f32| ((v as i16 as i32) + cx as i32) as i16 as i32;
    let (line_bottom, line_top) = (img_h - (crop.1 + crop.3) as i32, img_h - crop.1 as i32);
    let mut out = Vec::with_capacity(raw.words.len());
    let mut ws = 0usize;
    for w in &raw.words {
        let we = ws + w.unichar_ids.len();
        let mut blobs = Vec::with_capacity(we - ws);
        for i in ws..we {
            if i + 1 < cb.len() {
                blobs.push((
                    tbox_x((cb[i] as f32 * sf).floor()),
                    tbox_x((cb[i + 1] as f32 * sf).ceil()),
                ));
            }
        }
        out.push(UnitWord {
            word: w.clone(),
            lang: lang.to_string(),
            lang_index,
            blobs,
            line_bottom,
            line_top,
            failed: false,
        });
        ws = we;
        if ws < ids.len() && ids[ws] == crate::beam::UNICHAR_SPACE {
            ws += 1;
        }
    }
    out
}

/// Multi-language recognizer: `MultiSession::recognize_unit` (language selection, `most_recently_used_`).
pub struct MultiUnits<'a, 'e> {
    pub s: &'a mut MultiSession<'e>,
    pub m: &'e MultiEngine,
}

impl UnitRecognizer for MultiUnits<'_, '_> {
    fn begin_page(&mut self) {
        self.s.reset_page();
    }
    fn recognize_unit(
        &mut self,
        img: ImageRef<'_>,
        crop: Rect,
        _whole_image: bool,
        werd: UnitWerd,
    ) -> Result<Vec<UnitWord>> {
        let u = self.s.recognize_unit(img, crop, werd)?;
        Ok(self.unit_words(img, crop, u))
    }
    fn recognize_units(
        &mut self,
        items: &[(ImageRef<'_>, Rect, bool, UnitWerd)],
    ) -> Vec<Result<Vec<UnitWord>>> {
        let its: Vec<(ImageRef<'_>, Rect, UnitWerd)> =
            items.iter().map(|&(i, c, _, werd)| (i, c, werd)).collect();
        let rs = self.s.recognize_units(&its);
        rs.into_iter()
            .zip(items)
            .map(|(r, &(img, crop, ..))| r.map(|u| self.unit_words(img, crop, u)))
            .collect()
    }
    fn independent_units(&self) -> bool {
        self.m.langs.len() <= 1
    }
    fn max_batch(&self) -> usize {
        self.m.langs[0].engine.max_batch()
    }
    fn unicharset(&self, lang_index: usize) -> &crate::unichar::UnicharsetExt {
        &self.m.langs[lang_index].us
    }
    fn lang_code(&self, lang_index: usize) -> String {
        self.m.langs[lang_index].code.clone()
    }
    fn layout_params(&self) -> super::lparams::LayoutParams {
        super::lparams::LayoutParams::from_langs(
            &self.m.langs[0].params,
            self.m.langs[1..].iter().map(|l| &l.params),
        )
    }
}

impl MultiUnits<'_, '_> {
    /// Page words from a unit result
    fn unit_words(
        &self,
        img: ImageRef<'_>,
        crop: Rect,
        u: crate::multilang::UnitOutput,
    ) -> Vec<UnitWord> {
        let h = img.height() as i32;
        let mut out = Vec::with_capacity(u.words.len());
        for lw in u.words {
            let c = u
                .parts
                .get(lw.lang)
                .and_then(|p| p.as_ref())
                .map_or(crop, |p| p.crop);
            out.push(UnitWord {
                word: lw.word,
                lang: self.m.langs[lw.lang].code.clone(),
                lang_index: lw.lang,
                blobs: lw.blobs,
                line_bottom: h - (c.1 + c.3) as i32,
                line_top: h - c.1 as i32,
                failed: lw.failed,
            });
        }
        out
    }
}

/// `RemoveEnclosingCircle` (pagesegmain.cpp, `kMaxCircleErosions` = 8): `pixc` = everything not reachable
/// from the border through white pixels (`pixSeedfillBinary` of the set 1-pixel border inside the inverted
/// image, 4-connected, inverted back); `pixc` is eroded with a 3x3 brick until the number of 8-connected
/// components of `bin & pixc` has gone up and then down again, and the image at the minimum is returned.
/// `None` (no minimum found) keeps the original binary image.
fn remove_enclosing_circle(bin: &Bitmap) -> Option<Bitmap> {
    use super::lept;
    const K_MAX_CIRCLE_EROSIONS: i32 = 8;
    let (w, h) = (bin.w, bin.h);
    let inv = Bitmap {
        w,
        h,
        data: bin.data.iter().map(|&v| v ^ 1).collect(),
    };
    let mut border = Bitmap::new(w, h);
    for x in 0..w {
        border.set(x, 0, true);
        border.set(x, h - 1, true);
    }
    for y in 0..h {
        border.set(0, y, true);
        border.set(w - 1, y, true);
    }
    let mut pixc = lept::seedfill_binary(&border, &inv, 4);
    pixc.data.iter_mut().for_each(|v| *v ^= 1);
    let mut max_count = lept::conn_comp(&lept::and(bin, &pixc), 8, false).len();
    let mut min_count = usize::MAX;
    let mut pixout = None;
    for i in 1..K_MAX_CIRCLE_EROSIONS {
        pixc = lept::erode_brick(&pixc, 3, 3);
        let pixt = lept::and(bin, &pixc);
        let count = lept::conn_comp(&pixt, 8, false).len();
        if i == 1 || count > max_count {
            max_count = count;
            min_count = count;
        } else if count < min_count {
            min_count = count;
            pixout = Some(pixt);
        } else {
            break;
        }
    }
    pixout
}

/// Supported PSMs (this version).
fn check_psm(p: i32) -> Result<()> {
    match p {
        psm::AUTO_OSD
        | psm::SPARSE_TEXT_OSD
        | psm::AUTO_ONLY
        | psm::AUTO
        | psm::SINGLE_COLUMN
        | psm::SINGLE_BLOCK_VERT_TEXT
        | psm::SPARSE_TEXT
        | psm::SINGLE_BLOCK
        | psm::SINGLE_LINE
        | psm::SINGLE_WORD
        | psm::CIRCLE_WORD
        | psm::SINGLE_CHAR
        | psm::RAW_LINE => Ok(()),
        0..=13 => Err(Error::Unsupported(format!(
            "page segmentation mode {p} not implemented yet"
        ))),
        _ => Err(Error::InvalidInput(format!(
            "invalid page segmentation mode {p}"
        ))),
    }
}

/// Size limits of a recognized image: `Options::max_input_pixels` (0: no limit) and 32767 pixels per side.
pub(crate) fn check_size(w: usize, h: usize, max_input_pixels: usize) -> Result<()> {
    if max_input_pixels > 0 && w.saturating_mul(h) > max_input_pixels {
        return Err(Error::ImageTooLarge {
            w,
            h,
            reason: format!("{} pixels > max_input_pixels {max_input_pixels}", w * h),
        });
    }
    if w > i16::MAX as usize || h > i16::MAX as usize {
        // find_components: "Input image too large!"
        return Err(Error::ImageTooLarge {
            w,
            h,
            reason: "size > 32767".into(),
        });
    }
    Ok(())
}

/// Common page flow: thresholding + layout analysis + recognition.
pub fn recognize_page_with<R: UnitRecognizer + Send>(
    img: ImageRef<'_>,
    opt: &PageOptions,
    recs: &mut [R],
) -> Result<result::Page> {
    check_psm(opt.psm)?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err(Error::EmptyImage { w, h });
    }
    check_size(w, h, opt.line.max_input_pixels)?;
    let dpi = thresh::effective_dpi(opt.source_dpi, opt.user_dpi);
    // CFTIME=1: stage timings to stderr
    // thresholding parallelism (row blocks; the result is independent of the thread count)
    let bin = super::par::with_threads(opt.threads, || {
        thresh::threshold_ref(img, dpi, &opt.threshold)
    });
    let mut lp = opt
        .layout
        .clone()
        .unwrap_or_else(|| recs[0].layout_params());
    if lp.osd.is_none() {
        lp.osd = opt.osd.clone();
    }
    if lp.messages.is_none() {
        lp.messages = opt.messages.clone();
    }
    // SegmentPage: a UNLV zone file replaces block finding (PSM_SINGLE_BLOCK on the zones)
    let zones = match super::uzn::segment_page_zones(opt.input_name.as_deref(), opt.psm, bin.h) {
        Some((msg, zones)) => {
            lp.tprintf(msg);
            super::uzn::check_zones(&zones, bin.w, bin.h)?;
            zones
        }
        None => Vec::new(),
    };
    // SegmentPage, modes without AutoPageSeg: PSM 9 removes the enclosing circle from the binary image
    // (not with a zone file: the mode is PSM_SINGLE_BLOCK then)
    let bin = if opt.psm == psm::CIRCLE_WORD && zones.is_empty() {
        remove_enclosing_circle(&bin).unwrap_or(bin)
    } else {
        bin
    };
    // layout analysis internal parallelism (result independent of the thread count)
    let (mut heap, blocks, est) = super::par::with_threads(opt.threads, || {
        segment_page_owned(bin, dpi, opt.psm, major_rtl(recs), &lp, &zones)
    });
    let estimated_resolution = if est != dpi { est } else { 0 };
    if opt.psm == psm::AUTO_ONLY {
        // layout analysis only (no recognition)
        let blocks = super::recog::layout_blocks(&heap, &blocks);
        return Ok(result::Page {
            width: w as i32,
            height: h as i32,
            dpi,
            blocks,
            rect: None,
            scaled_yres: dpi,
            estimated_resolution,
        });
    }
    let blocks = recog::recognize_blocks(&mut heap, &blocks, img, opt.psm, recs)?;
    // the layout structures are not needed any more (the sessions' buffers are released by the caller)
    drop(heap);
    Ok(result::Page {
        width: w as i32,
        height: h as i32,
        dpi,
        blocks,
        rect: None,
        scaled_yres: dpi,
        estimated_resolution,
    })
}

fn major_rtl<R: UnitRecognizer>(recs: &[R]) -> bool {
    super::recog::major_right_to_left(recs[0].unicharset(0))
}

/// `TessBaseAPI::FindLines`: `PrepareForPageseg` (Devanagari headline split) -> `SegmentPage` (AutoPageSeg
/// or single block + TextordPage depending on PSM) -> `PrepareForTessOCR` (refreshing word blobs from the
/// original image if the split strategies differ). `bin`: thresholded image. Returns: heap and blocks (reading order).
pub fn segment_page(
    bin: &super::outline::Bitmap,
    dpi: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
) -> (super::blobbox::Heap, Vec<u32>) {
    let (heap, blocks, _) = segment_page_est(bin, dpi, pageseg_mode, rtl, lp);
    (heap, blocks)
}

/// [`segment_page`] + the resolution estimated by AutoPageSeg (`dpi` if there is no estimate or no AutoPageSeg).
pub fn segment_page_est(
    bin: &super::outline::Bitmap,
    dpi: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
) -> (super::blobbox::Heap, Vec<u32>, i32) {
    segment_page_zones(bin, dpi, pageseg_mode, rtl, lp, &[])
}

/// [`segment_page_est`] with the blocks of a UNLV zone file (`zones`, see [`super::uzn`]; empty: none).
pub fn segment_page_zones(
    bin: &super::outline::Bitmap,
    dpi: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
    zones: &[super::uzn::Zone],
) -> (super::blobbox::Heap, Vec<u32>, i32) {
    let seg_bin = super::devanagari::split(bin, lp.pageseg_devanagari_split_strategy, None)
        .unwrap_or_else(|| bin.clone());
    segment_split(seg_bin, Some(bin), dpi, pageseg_mode, rtl, lp, zones)
}

/// [`segment_page_est`] taking the thresholded image: without Devanagari splitting (the default) the layout
/// analysis works on `bin` itself instead of a copy.
fn segment_page_owned(
    bin: super::outline::Bitmap,
    dpi: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
    zones: &[super::uzn::Zone],
) -> (super::blobbox::Heap, Vec<u32>, i32) {
    use super::devanagari::NO_SPLIT;
    if lp.pageseg_devanagari_split_strategy == NO_SPLIT
        && lp.ocr_devanagari_split_strategy == NO_SPLIT
    {
        // `split` returns None and `prepare_for_ocr` does not read the original image
        return segment_split(bin, None, dpi, pageseg_mode, rtl, lp, zones);
    }
    segment_page_zones(&bin, dpi, pageseg_mode, rtl, lp, zones)
}

/// Layout analysis on `seg_bin` (the possibly split image, modified: lines are removed); `orig`: the thresholded
/// image for `prepare_for_ocr` (`None` only when both split strategies are NO_SPLIT).
/// `zones`: UNLV zone blocks (non-empty: `PSM_SINGLE_BLOCK` on them instead of `pageseg_mode`).
fn segment_split(
    mut seg_bin: super::outline::Bitmap,
    orig: Option<&super::outline::Bitmap>,
    dpi: i32,
    pageseg_mode: i32,
    rtl: bool,
    lp: &super::lparams::LayoutParams,
    zones: &[super::uzn::Zone],
) -> (super::blobbox::Heap, Vec<u32>, i32) {
    let (mut heap, blocks, est) = if !zones.is_empty() {
        // SegmentPage: "UNLV file present. Use PSM_SINGLE_BLOCK."
        let (heap, b) = super::textord::textord_page_zones(&seg_bin, zones, lp);
        (heap, b, dpi)
    } else if psm::osd_enabled(pageseg_mode)
        || psm::block_find_enabled(pageseg_mode)
        || psm::sparse(pageseg_mode)
    {
        // SegmentPage -> AutoPageSeg (column finding) + TextordPage
        let (heap, b, out) =
            super::textord::textord_page_auto_in(&mut seg_bin, true, dpi, pageseg_mode, rtl, lp);
        (heap, b, out.resolution)
    } else {
        // SegmentPage: PSM 5-10/13 the whole page is a single block
        let (mut heap, b) = super::textord::textord_page_single_block(&seg_bin, pageseg_mode, lp);
        // the whole-page block: block->set_right_to_left(right_to_left())
        for &blk in &b {
            heap.ocr.blocks[blk as usize].right_to_left = rtl;
        }
        (heap, b, dpi)
    };
    match orig {
        Some(bin) => super::devanagari::prepare_for_ocr(
            &mut heap,
            &blocks,
            bin,
            lp.pageseg_devanagari_split_strategy,
            lp.ocr_devanagari_split_strategy,
        ),
        // both strategies NO_SPLIT: nothing to refresh (the original image is not read)
        None => drop(seg_bin),
    }
    (heap, blocks, est)
}

impl<'e> Session<'e> {
    /// Recognizes a page (Tesseract `TessBaseAPI::Recognize` + result iterator). Single thread.
    pub fn recognize_page<'a>(
        &mut self,
        img: impl Into<ImageRef<'a>>,
        opt: &PageOptions,
    ) -> Result<result::Page> {
        let engine = self.engine();
        let mut r = [SessionUnits {
            s: self,
            opt: opt.line.clone(),
            engine,
        }];
        recognize_page_with(img.into(), opt, &mut r)
    }
}

impl Engine {
    /// Recognizes a page; in `opt.threads` threads (line/word units in parallel, identical result).
    pub fn recognize_page<'a>(
        &self,
        img: impl Into<ImageRef<'a>>,
        opt: &PageOptions,
    ) -> Result<result::Page> {
        let n = opt.threads.max(1);
        let mut sessions: Vec<Session<'_>> = (0..n).map(|_| self.session()).collect();
        let mut recs: Vec<SessionUnits<'_, '_>> = sessions
            .iter_mut()
            .map(|s| SessionUnits {
                s,
                opt: opt.line.clone(),
                engine: self,
            })
            .collect();
        recognize_page_with(img.into(), opt, &mut recs)
    }
}

/// Multi-language page recognition (the base language's PSM is `opt.psm`; sub-languages choose their word
/// crop with their own `tessedit_pageseg_mode`). In a single language `opt.threads` threads are used; with
/// multiple languages units are recognized sequentially to preserve Tesseract's language-order state.
pub fn recognize_page_multi(
    m: &MultiEngine,
    img: ImageRef<'_>,
    opt: &PageOptions,
) -> Result<result::Page> {
    let n = if m.langs.len() <= 1 {
        opt.threads.max(1)
    } else {
        1
    };
    let mut sessions: Vec<MultiSession<'_>> = (0..n).map(|_| m.session()).collect();
    let mut recs: Vec<MultiUnits<'_, '_>> =
        sessions.iter_mut().map(|s| MultiUnits { s, m }).collect();
    recognize_page_with(img, opt, &mut recs)
}
