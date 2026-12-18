// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccmain/osdetect.cpp, src/api/baseapi.cpp
//   (C) Copyright 2008, Google Inc.
//   (C) Copyright 2006, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Orientation and script detection (OSD): port of Tesseract osdetect.cpp (`orientation_and_script_detection`,
//! `os_detect`, `os_detect_blobs`, `os_detect_blob`, `OrientationDetector`, `ScriptDetector`,
//! `OSResults`) and `TessBaseAPI::DetectOrientationScript` / `GetOsdText` (PSM 0 output).
//!
//! Classification is done with the legacy static classifier in `osd.traineddata` (see [`classify`]):
//! each blob is converted to a TBLOB by polygon approximation, normalized in 4 orientations (0/90/180/270),
//! character-normalized integer features are extracted, and it is scored with the class pruner + integer matcher.
//! Intermediate states were compared bit-exactly against `ref/osd/osddump`.
//!
//! Flows:
//! - **PSM 0** (`tesseract img - --psm 0`): [`detect_page`] / [`orientation_and_script_detection`]
//!   (Tesseract `TessBaseAPI::DetectOS`: from the re-thresholded binary image the line and image
//!   regions are removed, `find_components` + `filter_blobs`, blob filter, QR-ordered sampling) and
//!   [`OsdResult::to_tesseract_text`].
//! - **PSM 1 / 12**: in the page layout `SetupPageSegAndDetectOrientation` the blobs chosen by the vertical text
//!   test are passed to [`os_detect_blobs`] (allowed scripts come from the recognition language,
//!   [`OsdModel::allowed_scripts`]); the orientation decision is made by [`auto_osd_orientation`] and
//!   passed to `ColumnFinder::CorrectOrientation(block, vertical_text, osd_orientation)`.
// The formatting is preserved so that loops and conditions match the C++ source line by line.
#![allow(
    clippy::needless_range_loop,
    clippy::type_complexity,
    clippy::collapsible_if,
    clippy::nonminimal_bool
)]
pub mod classify;
pub mod intfx;
pub mod model;
pub mod poly;

pub use model::{OsdModel, unicharset_script_names};

use crate::error::{Error, Result};
use crate::page::blobbox::Heap;
use crate::page::geom::FCoord;
use crate::page::outline::{Bitmap, CBlob, Outlines};
use classify::BlobChoice;
use poly::TBlob;

/// osdetect.h kMaxNumberOfScripts
pub const MAX_NUMBER_OF_SCRIPTS: usize = 116 + 1 + 2 + 1;
const K_SIZE_RATIO_TO_REJECT: f32 = 2.0;
const K_MIN_ACCEPTABLE_BLOB_HEIGHT: i32 = 10;
const K_SCRIPT_ACCEPT_RATIO: f32 = 1.3;
const K_HAN_RATIO_IN_KOREAN: f32 = 0.7;
const K_HAN_RATIO_IN_JAPANESE: f32 = 0.3;
const K_NON_AMBIGUOUS_MARGIN: f32 = 1.0;
/// kMinCredibleResolution
const K_MIN_CREDIBLE_RESOLUTION: i32 = 70;
/// normalis.h
const K_BLN_XHEIGHT: i32 = 128;
const K_BLN_BASELINE_OFFSET: i32 = 64;

/// OSD parameters (Tesseract defaults).
#[derive(Clone, Copy, Debug)]
pub struct OsdParams {
    /// `min_characters_to_try` (50): at most 5 times that many blobs are sampled; if fewer than half exist the page is skipped.
    pub min_characters_to_try: i32,
    /// `min_orientation_margin` (7.0): weak orientation decision threshold for PSM 1/12.
    pub min_orientation_margin: f64,
}

impl Default for OsdParams {
    fn default() -> Self {
        OsdParams {
            min_characters_to_try: 50,
            min_orientation_margin: 7.0,
        }
    }
}

/// OSBestResult
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OsBestResult {
    pub orientation_id: i32,
    pub script_id: i32,
    pub sconfidence: f32,
    pub oconfidence: f32,
}

/// OSResults: log scores of the 4 orientations and the script counts in each orientation.
#[derive(Clone, Debug, PartialEq)]
pub struct OsResults {
    pub orientations: [f32; 4],
    pub scripts_na: [[f32; MAX_NUMBER_OF_SCRIPTS]; 4],
    pub best_result: OsBestResult,
}

impl Default for OsResults {
    fn default() -> Self {
        OsResults {
            orientations: [0.0; 4],
            scripts_na: [[0.0; MAX_NUMBER_OF_SCRIPTS]; 4],
            best_result: OsBestResult::default(),
        }
    }
}

impl OsResults {
    /// `OSResults::update_best_orientation`
    pub fn update_best_orientation(&mut self) {
        let o = &self.orientations;
        let mut first = o[0];
        let mut second = o[1];
        self.best_result.orientation_id = 0;
        if o[0] < o[1] {
            first = o[1];
            second = o[0];
            self.best_result.orientation_id = 1;
        }
        for (i, &v) in o.iter().enumerate().skip(2) {
            if v > first {
                second = first;
                first = v;
                self.best_result.orientation_id = i as i32;
            } else if v > second {
                second = v;
            }
        }
        self.best_result.oconfidence = first - second;
    }

    /// `OSResults::set_best_orientation`
    pub fn set_best_orientation(&mut self, orientation_id: i32) {
        self.best_result.orientation_id = orientation_id;
        self.best_result.oconfidence = 0.0;
    }

    /// `OSResults::update_best_script` (0 = "NULL" is skipped)
    pub fn update_best_script(&mut self, orientation: i32) {
        let s = &self.scripts_na[orientation as usize];
        let mut first = s[1];
        let mut second = s[2];
        self.best_result.script_id = 1;
        if s[1] < s[2] {
            first = s[2];
            second = s[1];
            self.best_result.script_id = 2;
        }
        for (i, &v) in s.iter().enumerate().skip(3) {
            if v > first {
                self.best_result.script_id = i as i32;
                second = first;
                first = v;
            } else if v > second {
                second = v;
            }
        }
        self.best_result.sconfidence = if second == 0.0 {
            2.0
        } else {
            ((first / second) as f64 - 1.0) / (K_SCRIPT_ACCEPT_RATIO as f64 - 1.0)
        } as f32;
    }

    /// `OSResults::get_best_script`: the highest-scoring script other than "Common" and "NULL".
    pub fn get_best_script(&self, model: &OsdModel, orientation_id: i32) -> i32 {
        let s = &self.scripts_na[orientation_id as usize];
        let mut max_id: i32 = -1;
        for (j, &v) in s.iter().enumerate() {
            let name = model.script_name(j as i32);
            if name != "Common" && name != "NULL" && (max_id == -1 || v > s[max_id as usize]) {
                max_id = j as i32;
            }
        }
        max_id
    }

    /// `OSResults::accumulate`
    pub fn accumulate(&mut self, o: &OsResults) {
        for i in 0..4 {
            self.orientations[i] += o.orientations[i];
            for j in 0..MAX_NUMBER_OF_SCRIPTS {
                self.scripts_na[i][j] += o.scripts_na[i][j];
            }
        }
        self.update_best_orientation();
        let bo = self.best_result.orientation_id;
        self.update_best_script(bo);
    }
}

/// Result of an OSD run.
#[derive(Clone, Debug, Default)]
pub struct OsdDetection {
    pub osr: OsResults,
    /// number of blobs evaluated; 0 = failure ("Too few characters")
    pub blobs_evaluated: i32,
    /// messages Tesseract writes to stderr (in order, with line endings)
    pub messages: Vec<String>,
}

/// Result of `TessBaseAPI::DetectOrientationScript`.
#[derive(Clone, Debug, PartialEq)]
pub struct OsdResult {
    /// detected orientation: clockwise rotation angle of the image (0/90/180/270)
    pub orientation_deg: i32,
    /// clockwise rotation needed to make the text upright (`OrientationIdToValue`)
    pub rotate: i32,
    pub orientation_conf: f32,
    pub script: String,
    pub script_id: i32,
    pub script_conf: f32,
    /// orientation id (0..3; `orientation_deg / 90`)
    pub orientation_id: i32,
}

/// `OrientationIdToValue`
pub fn orientation_id_to_value(id: i32) -> i32 {
    match id {
        0 => 0,
        1 => 270,
        2 => 180,
        3 => 90,
        _ => -1,
    }
}

/// C `printf("%.2f")` (macOS/glibc: round-half-to-even on exact ties).
fn c_fixed2(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "nan".into()
        } else if v > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    // full decimal expansion of an f64 (up to 1074 digits for |v| < 2^53; 1100 is enough here)
    let s = format!("{:.1100}", v.abs());
    let (ip, fp) = s.split_once('.').unwrap();
    let fb = fp.as_bytes();
    let mut digits: Vec<u8> = ip.bytes().chain(fb[..2].iter().copied()).collect();
    let rest = &fb[2..];
    let round_up = match rest.first() {
        Some(&d) if d > b'5' => true,
        Some(&b'5') => {
            rest[1..].iter().any(|&c| c != b'0') || (digits.last().unwrap() - b'0') % 2 == 1
        }
        _ => false,
    };
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let n = digits.len();
    let mut out = String::new();
    if v.is_sign_negative() {
        out.push('-');
    }
    out.push_str(std::str::from_utf8(&digits[..n - 2]).unwrap());
    out.push('.');
    out.push_str(std::str::from_utf8(&digits[n - 2..]).unwrap());
    out
}

impl OsdResult {
    /// `TessBaseAPI::DetectOrientationScript(orient_deg, orient_conf, script_name, script_conf)`
    pub fn from_osr(model: &OsdModel, osr: &OsResults) -> OsdResult {
        let orient_id = osr.best_result.orientation_id;
        let script_id = osr.get_best_script(model, orient_id);
        OsdResult {
            orientation_deg: orient_id * 90,
            rotate: orientation_id_to_value(orient_id),
            orientation_conf: osr.best_result.oconfidence,
            script: model.script_name(script_id).to_string(),
            script_id,
            script_conf: osr.best_result.sconfidence,
            orientation_id: orient_id,
        }
    }

    /// `TessBaseAPI::GetOsdText(page_number)`: PSM 0 output (parsed by pytesseract `image_to_osd`).
    pub fn to_tesseract_text(&self, page_number: i32) -> String {
        format!(
            "Page number: {page_number}\nOrientation in degrees: {}\nRotate: {}\nOrientation confidence: {}\nScript: {}\nScript confidence: {}\n",
            self.orientation_deg,
            orientation_id_to_value(self.orientation_deg / 90),
            c_fixed2(self.orientation_conf as f64),
            self.script,
            c_fixed2(self.script_conf as f64)
        )
    }
}

/// QRSequenceGenerator: bit-reversed order of the range [0, n).
struct QrSequence {
    n: i32,
    next_num: i32,
    num_bits: i32,
}

impl QrSequence {
    fn new(n: i32) -> Self {
        QrSequence {
            n,
            next_num: 0,
            num_bits: ((n as f64).ln() / 2.0f64.ln()).ceil() as i32,
        }
    }
    fn reversed(&self, mut in_val: i32) -> i32 {
        let mut bit_pos = self.num_bits;
        let mut out = 0;
        while bit_pos > 0 {
            bit_pos -= 1;
            out |= in_val & 1;
            if bit_pos > 0 {
                out <<= 1;
            }
            in_val >>= 1;
        }
        out
    }
    fn get_val(&mut self) -> i32 {
        let max = 1i32 << self.num_bits;
        if self.next_num >= max {
            return -1;
        }
        let mut n = self.next_num;
        while self.next_num < max {
            n = self.reversed(self.next_num);
            self.next_num += 1;
            if n < self.n {
                break;
            }
        }
        if self.next_num > max { -1 } else { n }
    }
}

/// Script ids (ScriptDetector constructor)
struct ScriptIds {
    katakana: i32,
    hiragana: i32,
    han: i32,
    hangul: i32,
    latin: i32,
    fraktur: i32,
    japanese: i32,
    korean: i32,
}

impl ScriptIds {
    fn new(m: &OsdModel) -> Self {
        ScriptIds {
            katakana: m.script_id("Katakana"),
            hiragana: m.script_id("Hiragana"),
            han: m.script_id("Han"),
            hangul: m.script_id("Hangul"),
            latin: m.script_id("Latin"),
            fraktur: m.script_id("Fraktur"),
            japanese: m.script_id("Japanese"),
            korean: m.script_id("Korean"),
        }
    }
}

/// `OrientationDetector::detect_blob`
fn orientation_detect_blob(osr: &mut OsResults, allowed: &[i32], scores: &[Vec<BlobChoice>; 4]) {
    let mut blob_o_score = [0.0f32; 4];
    let mut total = 0.0f32;
    for i in 0..4 {
        if scores[i].is_empty() {
            continue;
        }
        let choice = if !allowed.is_empty() {
            scores[i].iter().find(|c| allowed.contains(&c.script_id))
        } else {
            scores[i].first()
        };
        if let Some(c) = choice {
            // 1 + 0.05 * certainty (double; clang: fmuladd)
            let v = if crate::act::fma_contract() {
                0.05f64.mul_add(c.certainty as f64, 1.0)
            } else {
                1.0 + 0.05 * c.certainty as f64
            };
            blob_o_score[i] = v as f32;
            total += blob_o_score[i];
        }
    }
    if total == 0.0 {
        return;
    }
    let mut worst = 0.0f32;
    let mut num_good = 0;
    for &f in &blob_o_score {
        if f > 0.0 {
            num_good += 1;
            if worst == 0.0 || f < worst {
                worst = f;
            }
        }
    }
    if num_good == 1 {
        worst /= 2.0;
    }
    for f in blob_o_score.iter_mut() {
        if *f == 0.0 {
            *f = worst;
            total += worst;
        }
    }
    let mut i = 0;
    while total != 0.0 && i < 4 {
        osr.orientations[i] += (blob_o_score[i] / total).ln();
        i += 1;
    }
}

/// `ScriptDetector::detect_blob`
fn script_detect_blob(
    model: &OsdModel,
    ids: &ScriptIds,
    osr: &mut OsResults,
    allowed: &[i32],
    scores: &[Vec<BlobChoice>; 4],
) -> Result<()> {
    for i in 0..4 {
        let mut done = [false; MAX_NUMBER_OF_SCRIPTS];
        let mut prev_score = -1.0f32;
        let mut script_count = 0;
        let mut prev_id = -1i32;
        let mut prev_fontinfo_id = -1i32;
        let mut prev_unichar: &[u8] = b"";
        for choice in &scores[i] {
            let id = choice.script_id;
            if !allowed.is_empty() && !allowed.contains(&id) {
                continue;
            }
            // std::vector<bool>::at: an out-of-range id (-1 = speckle) throws
            if id < 0 || id as usize >= MAX_NUMBER_OF_SCRIPTS {
                return Err(Error::InvalidInput(format!(
                    "OSD: invalid script id {id} (Tesseract: std::out_of_range)"
                )));
            }
            if done[id as usize] {
                continue;
            }
            done[id as usize] = true;
            let unichar = model.unichar(choice.unichar_id);
            if prev_score < 0.0 {
                prev_score = -choice.certainty;
                script_count = 1;
                prev_id = id;
                prev_unichar = unichar;
                prev_fontinfo_id = choice.fontinfo_id;
            } else if -choice.certainty < prev_score + K_NON_AMBIGUOUS_MARGIN {
                script_count += 1;
            }
            if prev_unichar.len() == 1 && unichar.first().is_some_and(|&b| b.is_ascii_digit()) {
                break;
            }
            if script_count >= 2 {
                break;
            }
        }
        if script_count == 1 {
            let s = &mut osr.scripts_na[i];
            s[prev_id as usize] += 1.0;
            if prev_id == ids.latin && prev_fontinfo_id >= 0 {
                let props = model
                    .font_props
                    .get(prev_fontinfo_id as usize)
                    .copied()
                    .ok_or_else(|| Error::InvalidInput("OSD: fontinfo id out of range".into()))?;
                if props & 16 != 0 {
                    s[prev_id as usize] -= 1.0;
                    s[ids.fraktur as usize] += 1.0;
                }
            }
            if prev_id == ids.katakana {
                s[ids.japanese as usize] += 1.0;
            }
            if prev_id == ids.hiragana {
                s[ids.japanese as usize] += 1.0;
            }
            if prev_id == ids.hangul {
                s[ids.korean as usize] += 1.0;
            }
            if prev_id == ids.han {
                s[ids.korean as usize] += K_HAN_RATIO_IN_KOREAN;
                s[ids.japanese as usize] += K_HAN_RATIO_IN_JAPANESE;
            }
        }
    }
    Ok(())
}

/// Classification choices in the four orientations (`os_detect_blob`'s `ratings[4]`).
pub fn classify_blob_orientations(model: &OsdModel, tblob: &TBlob) -> [Vec<BlobChoice>; 4] {
    let bx = tblob.bounding_box();
    const ROT: [FCoord; 4] = [
        FCoord::new(1.0, 0.0),
        FCoord::new(0.0, 1.0),
        FCoord::new(-1.0, 0.0),
        FCoord::new(0.0, -1.0),
    ];
    std::array::from_fn(|i| {
        let mut scaling = K_BLN_XHEIGHT as f32 / bx.height() as f32;
        let mut x_origin = (bx.l + bx.r) as f32 / 2.0;
        let mut y_origin = (bx.b + bx.t) as f32 / 2.0;
        if i == 0 || i == 2 {
            y_origin = if i == 0 { bx.b } else { bx.t } as f32;
        } else {
            scaling = K_BLN_XHEIGHT as f32 / bx.width() as f32;
            x_origin = if i == 1 { bx.l } else { bx.r } as f32;
        }
        let mut rb = tblob.clone();
        rb.normalize(
            ROT[i],
            x_origin,
            y_origin,
            scaling,
            0.0,
            K_BLN_BASELINE_OFFSET as f32,
        );
        classify::adaptive_classifier(model, &rb)
    })
}

/// Per-blob detail (for the verification dump).
pub struct BlobTrace<'a> {
    pub seq_index: i32,
    pub tblob: &'a TBlob,
    pub ratings: &'a [Vec<BlobChoice>; 4],
    pub osr: &'a OsResults,
}

/// `os_detect_blobs(allowed_scripts, blob_list, osr, tess)`: blobs (C_BLOBs, in the `ols`
/// store) are sampled in QR order. If `allowed_scripts` is empty there is no restriction.
pub fn os_detect_blobs(
    model: &OsdModel,
    ols: &Outlines,
    blobs: &[CBlob],
    allowed_scripts: &[i32],
    params: &OsdParams,
) -> Result<OsdDetection> {
    os_detect_blobs_traced(model, ols, blobs, allowed_scripts, params, &mut |_| {})
}

/// [`os_detect_blobs`]; `trace` is called after each blob.
pub fn os_detect_blobs_traced(
    model: &OsdModel,
    ols: &Outlines,
    blobs: &[CBlob],
    allowed_scripts: &[i32],
    params: &OsdParams,
    trace: &mut dyn FnMut(&BlobTrace<'_>),
) -> Result<OsdDetection> {
    let mut det = OsdDetection::default();
    let min_chars = params.min_characters_to_try;
    let max_chars = 5 * min_chars;
    let n = blobs.len() as i32;
    let real_max = n.min(max_chars);
    if real_max < min_chars / 2 {
        det.messages
            .push("Too few characters. Skipping this page\n".into());
        return Ok(det);
    }
    let ids = ScriptIds::new(model);
    let mut seq = QrSequence::new(n);
    let osr = &mut det.osr;
    let mut evaluated = 0;
    for _ in 0..real_max {
        let idx = seq.get_val();
        if idx < 0 {
            return Err(Error::InvalidInput("OSD: QR sequence exhausted".into()));
        }
        let tblob = TBlob::polygonal_copy(ols, &blobs[idx as usize]);
        let ratings = classify_blob_orientations(model, &tblob);
        orientation_detect_blob(osr, allowed_scripts, &ratings);
        script_detect_blob(model, &ids, osr, allowed_scripts, &ratings)?;
        // OrientationDetector::get_orientation + ScriptDetector::must_stop. detect_blob always returns
        // false, so there is no early stop.
        osr.update_best_orientation();
        let o = osr.best_result.orientation_id;
        osr.update_best_script(o);
        trace(&BlobTrace {
            seq_index: idx,
            tblob: &tblob,
            ratings: &ratings,
            osr,
        });
        evaluated += 1;
    }
    osr.update_best_orientation();
    let o = osr.best_result.orientation_id;
    osr.update_best_script(o);
    det.blobs_evaluated = evaluated;
    Ok(det)
}

/// `os_detect(port_blocks, osr, tess)`: from the `blobs` lists of the TO_BLOCKs those blobs whose aspect ratio
/// does not exceed 2 and whose height is at least 10 are filtered. Returns: the filtered C_BLOBs.
pub fn os_detect_filter(h: &Heap, tbs: &[u32]) -> Vec<CBlob> {
    let mut out = Vec::new();
    for &tb in tbs {
        let block = h.to_blocks[tb as usize].block;
        if !h.ocr.blocks[block as usize].is_text() {
            continue;
        }
        for bb in h.bbl.ids(h.to_blocks[tb as usize].blobs) {
            let cb = h.cblobs[h.bb[bb as usize].cblob as usize];
            let bx = h.ols.blob_box(&cb);
            if bx.width() == 0 {
                continue;
            }
            let y_x = ((bx.height() as f32 * 1.0) / bx.width() as f32).abs();
            let x_y = 1.0f32 / y_x;
            let ratio = if x_y > y_x { x_y } else { y_x };
            if ratio > K_SIZE_RATIO_TO_REJECT {
                continue;
            }
            if bx.height() < K_MIN_ACCEPTABLE_BLOB_HEIGHT {
                continue;
            }
            out.push(cb);
        }
    }
    out
}

/// Result of [`prepare_page_blobs`].
pub struct PageBlobs {
    /// `find_components` heap (C_BLOBs in the `heap.ols` store)
    pub heap: Heap,
    /// TO_BLOCK id
    pub to_block: u32,
    /// resolution passed to `FindAndRemoveLines`
    pub resolution: i32,
    pub vertical_x: i32,
    pub vertical_y: i32,
    /// image with the line and image regions removed
    pub pix: Bitmap,
    /// Tesseract's stderr messages
    pub messages: Vec<String>,
}

/// Preparation for `orientation_and_script_detection` (`remove_nontext_regions` + `filter_blobs`).
/// `bin`: the thresholded page (Tesseract `pix_binary`), `xres`: the horizontal resolution of the image
/// (`pixGetXRes`; 0 = unknown).
pub fn prepare_page_blobs(bin: &Bitmap, xres: i32) -> PageBlobs {
    let mut messages = Vec::new();
    let mut pix = bin.clone();
    // remove_nontext_regions
    let resolution = if K_MIN_CREDIBLE_RESOLUTION > xres {
        messages.push(format!(
            "Warning. Invalid resolution {xres} dpi. Using {K_MIN_CREDIBLE_RESOLUTION} instead.\n"
        ));
        K_MIN_CREDIBLE_RESOLUTION
    } else {
        xres
    };
    let mut tvs = crate::page::tabvector::TabVectors::new();
    let v_lines = tvs.new_list();
    let h_lines = tvs.new_list();
    let (mut vx, mut vy) = (0, 1);
    crate::page::linefind::find_and_remove_lines(
        resolution, &mut pix, &mut vx, &mut vy, &mut tvs, v_lines, h_lines,
    );
    let im = crate::page::imagefind::find_images(&pix);
    crate::page::lept::subtract_in_place(&mut pix, &im);
    let (mut h, _block, tb) = crate::page::tordmain::find_components(&pix, false);
    // port_blocks is not empty: filter_blobs again (after the one from find_components)
    crate::page::tordmain::filter_blobs(&mut h, tb);
    PageBlobs {
        heap: h,
        to_block: tb,
        resolution,
        vertical_x: vx,
        vertical_y: vy,
        pix,
        messages,
    }
}

/// `orientation_and_script_detection(filename, osr, tess)` (assumes there is no UNLV region file).
pub fn orientation_and_script_detection(
    model: &OsdModel,
    bin: &Bitmap,
    xres: i32,
    params: &OsdParams,
) -> Result<OsdDetection> {
    let PageBlobs {
        heap: h,
        to_block: tb,
        mut messages,
        ..
    } = prepare_page_blobs(bin, xres);
    let blobs = os_detect_filter(&h, &[tb]);
    let mut det = os_detect_blobs(model, &h.ols, &blobs, &[], params)?;
    messages.append(&mut det.messages);
    det.messages = messages;
    Ok(det)
}

/// PSM 0 (`TessBaseAPI::DetectOS` + `DetectOrientationScript`): the image is thresholded like Tesseract
/// (`threshold`), then [`orientation_and_script_detection`]. `xres`: the horizontal
/// resolution of the image file (`pixGetXRes`, 0 = none; not affected by `user_defined_dpi`). `Ok((None, messages))`:
/// not enough characters (in Tesseract `GetOsdText` returns null, the CLI prints "Error during processing.").
pub fn detect_page(
    model: &OsdModel,
    img: crate::image::ImageRef<'_>,
    xres: i32,
    dpi: i32,
    threshold: &crate::page::thresh::ThresholdParams,
    params: &OsdParams,
) -> Result<(Option<OsdResult>, OsdDetection)> {
    let pix = match img {
        crate::image::ImageRef::Gray(g) => crate::netinput::Pix::Gray(g.clone()),
        crate::image::ImageRef::Pix(p) => p.clone(),
    };
    let bin = crate::page::thresh::threshold(&pix, dpi, threshold);
    let det = orientation_and_script_detection(model, &bin, xres, params)?;
    let r = if det.blobs_evaluated > 0 {
        Some(OsdResult::from_osr(model, &det.osr))
    } else {
        None
    };
    Ok((r, det))
}

/// PSM 1/12 orientation decision (`Tesseract::SetupPageSegAndDetectOrientation`): `osr` is the result of [`os_detect_blobs`].
/// Returns: the `osd_orientation` to pass to `ColumnFinder::CorrectOrientation`, whether the script is CJK
/// (`finder->set_cjk_script(true)`) and Tesseract's stderr message (if any).
#[derive(Clone, Debug, PartialEq)]
pub struct AutoOsdDecision {
    pub osd_orientation: i32,
    pub cjk: bool,
    pub message: Option<String>,
}

/// See [`AutoOsdDecision`]. `vertical_text`: result of the vertical text test; `num_blobs`: number of blobs
/// given to OSD (for the message).
pub fn auto_osd_orientation(
    model: &OsdModel,
    osr: &OsResults,
    vertical_text: bool,
    num_blobs: usize,
    params: &OsdParams,
) -> AutoOsdDecision {
    let mut osd_orientation = osr.best_result.orientation_id;
    let osd_score = osr.orientations[osd_orientation as usize] as f64;
    let mut osd_margin = params.min_orientation_margin * 2.0;
    for i in 0..4 {
        if i != osd_orientation as usize && osd_score - (osr.orientations[i] as f64) < osd_margin {
            osd_margin = osd_score - osr.orientations[i] as f64;
        }
    }
    let best_script_id = osr.best_result.script_id;
    let s = model.script_name(best_script_id);
    let cjk = best_script_id == model.script_id("Han") && model.script_id("Han") != 0
        || best_script_id == model.script_id("Hiragana") && model.script_id("Hiragana") != 0
        || best_script_id == model.script_id("Katakana") && model.script_id("Katakana") != 0
        || s == "Japanese"
        || s == "Korean"
        || s == "Hangul";
    let mut message = None;
    if osd_margin < params.min_orientation_margin {
        if !cjk && !vertical_text && osd_orientation == 2 {
            message = Some(format!(
                "OSD: Weak margin ({}), horiz textlines, not CJK: Don't rotate.\n",
                c_fixed2(osd_margin)
            ));
            osd_orientation = 0;
        } else {
            message = Some(format!(
                "OSD: Weak margin ({}) for {num_blobs} blob text block, but using orientation anyway: {osd_orientation}\n",
                c_fixed2(osd_margin)
            ));
        }
    }
    AutoOsdDecision {
        osd_orientation,
        cjk,
        message,
    }
}

/// OSD context handed to the page layout (PSM 1/12): Tesseract's separate `osd_tesseract_` instance and
/// allowed scripts converted from the recognition languages (`AddAllScriptsConverted`; empty if the main language is `osd`).
#[derive(Clone)]
pub struct OsdCtx {
    pub model: std::sync::Arc<OsdModel>,
    pub allowed_scripts: Vec<i32>,
    pub params: OsdParams,
}

impl std::fmt::Debug for OsdCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsdCtx")
            .field("allowed_scripts", &self.allowed_scripts)
            .finish()
    }
}

impl PartialEq for OsdCtx {
    fn eq(&self, o: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.model, &o.model) && self.allowed_scripts == o.allowed_scripts
    }
}

impl OsdCtx {
    /// The OSD part of `SetupPageSegAndDetectOrientation`: on the blobs chosen by the vertical text test
    /// (`osd_blobs`, C_BLOBs in the `ols` store) it runs `os_detect_blobs` + the orientation decision. Tesseract's
    /// `tprintf` messages are appended to `msgs` (`None`: silent). `osd_only` (PSM 0): only `os_detect_blobs`
    /// (no orientation decision or message). Returns: the decision to pass to `CorrectOrientation`.
    pub fn detect_for_layout(
        &self,
        ols: &Outlines,
        osd_blobs: &[CBlob],
        vertical_text: bool,
        osd_only: bool,
        msgs: Option<&crate::page::lparams::Messages>,
    ) -> Result<AutoOsdDecision> {
        let det = os_detect_blobs(
            &self.model,
            ols,
            osd_blobs,
            &self.allowed_scripts,
            &self.params,
        )?;
        let say = |m: &str| {
            if let Some(s) = msgs {
                s.push(m.trim_end_matches('\n'));
            }
        };
        for m in &det.messages {
            say(m);
        }
        if osd_only {
            return Ok(AutoOsdDecision {
                osd_orientation: 0,
                cjk: false,
                message: None,
            });
        }
        let d = auto_osd_orientation(
            &self.model,
            &det.osr,
            vertical_text,
            osd_blobs.len(),
            &self.params,
        );
        if let Some(m) = &d.message {
            say(m);
        }
        Ok(d)
    }
}
