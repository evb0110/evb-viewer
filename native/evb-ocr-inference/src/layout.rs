// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/otsuthr.cpp, src/ccmain/thresholder.cpp,
// src/ccmain/linerec.cpp
//   (C) Copyright 2008, Google Inc.
//   (C) Copyright 2013, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Single-word (PSM 8/10/13) crop: Tesseract's `Threshold` (Otsu) -> textord -> `LSTMRecognizeWord` ->
//! `GetRectImage` chain. PSM 7 and page modes go through `page::recog::line_units` / `page::api`.
//!
//! Bit-exact ports in this file: `OtsuThreshold` / `OtsuStats` / `ThresholdRectToPix` (per-channel Otsu,
//! `hi_value` polarity; in a color image if any channel says "black" it is black) and `GetRectImage`
//! (the box is expanded by `kImagePadding` = 4 px and clipped to the image).
use crate::page::recog::UnitWerd;
use crate::preprocess::Gray;

/// `kImagePadding`
pub const IMAGE_PADDING: usize = 4;

/// Box: (x, y, w, h), top-down coordinates.
pub type Rect = (usize, usize, usize, usize);

/// otsuthr.cpp `OtsuStats`: (best_t, H, best_omega_0)
#[allow(clippy::needless_range_loop)]
fn otsu_stats(hist: &[i32; 256]) -> (i32, i32, i32) {
    let mut h_tot = 0i32;
    let mut mu_total = 0f64;
    for (i, &c) in hist.iter().enumerate() {
        h_tot += c;
        mu_total += i as f64 * c as f64;
    }
    let (mut best_t, mut best_omega_0, mut best_sig) = (-1i32, 0i32, 0f64);
    let (mut omega_0, mut mu_t) = (0i32, 0f64);
    for t in 0..255 {
        omega_0 += hist[t];
        mu_t += t as f64 * hist[t] as f64;
        if omega_0 == 0 {
            continue;
        }
        let omega_1 = h_tot - omega_0;
        if omega_1 == 0 {
            break;
        }
        let mu_0 = mu_t / omega_0 as f64;
        let mu_1 = (mu_total - mu_t) / omega_1 as f64;
        let mut sig = mu_1 - mu_0;
        sig *= sig * omega_0 as f64 * omega_1 as f64;
        if best_t < 0 || sig > best_sig {
            best_sig = sig;
            best_t = t as i32;
            best_omega_0 = omega_0;
        }
    }
    (best_t, h_tot, best_omega_0)
}

/// 8-bit histogram. Four separate sub-histograms (so store->load dependencies are not chained for
/// consecutive identical values), summed at the end.
pub fn histogram(data: &[u8]) -> [i32; 256] {
    let mut h = [[0u32; 256]; 4];
    let mut it = data.chunks_exact(4);
    for c in &mut it {
        h[0][c[0] as usize] += 1;
        h[1][c[1] as usize] += 1;
        h[2][c[2] as usize] += 1;
        h[3][c[3] as usize] += 1;
    }
    for &v in it.remainder() {
        h[0][v as usize] += 1;
    }
    let mut out = [0i32; 256];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (h[0][i] + h[1][i] + h[2][i] + h[3][i]) as i32;
    }
    out
}

/// otsuthr.cpp `OtsuThreshold`: per channel (threshold, hi_value); hi_value -1 = channel carries no information.
pub fn otsu_threshold(planes: &[&Gray]) -> Vec<(i32, i32)> {
    let hists: Vec<[i32; 256]> = planes.iter().map(|p| histogram(&p.data)).collect();
    otsu_threshold_hist(&hists)
}

/// [`otsu_threshold`] from the channels' histograms.
pub fn otsu_threshold_hist(hists: &[[i32; 256]]) -> Vec<(i32, i32)> {
    let mut out = vec![(-1, -1); hists.len()];
    let (mut best_hi_value, mut best_hi_index, mut any_good, mut best_hi_dist) =
        (1, 0, false, 0f64);
    for (ch, hist) in hists.iter().enumerate() {
        let (t, h, omega0) = otsu_stats(hist);
        if omega0 == 0 || omega0 == h {
            continue; // empty channel
        }
        let hi_value = ((omega0 as f64) < h as f64 * 0.5) as i32;
        out[ch].0 = t;
        if omega0 as f64 > h as f64 * 0.75 {
            any_good = true;
            out[ch].1 = 0;
        } else if (omega0 as f64) < h as f64 * 0.25 {
            any_good = true;
            out[ch].1 = 1;
        } else {
            let dist = if hi_value != 0 {
                (h - omega0) as f64
            } else {
                omega0 as f64
            };
            if dist > best_hi_dist {
                best_hi_dist = dist;
                best_hi_value = hi_value;
                best_hi_index = ch;
            }
        }
    }
    if !any_good && !out.is_empty() {
        out[best_hi_index].1 = best_hi_value;
    }
    out
}

/// `ThresholdRectToPix`: true = black (foreground).
pub fn binarize(planes: &[&Gray]) -> Vec<bool> {
    let th = otsu_threshold(planes);
    let n = planes.first().map_or(0, |p| p.data.len());
    let mut out = vec![false; n];
    for (p, &(t, hi)) in planes.iter().zip(&th) {
        if hi < 0 {
            continue; // channel carries no threshold information
        }
        // black: (v > t) == (hi == 0); via a lookup table
        let mut lut = [false; 256];
        for (v, l) in lut.iter_mut().enumerate() {
            *l = (v as i32 > t) == (hi == 0);
        }
        for (o, &v) in out.iter_mut().zip(&p.data) {
            *o |= lut[v as usize];
        }
    }
    out
}

/// Crop box of the single word of PSM 13 (raw line): all blobs are one line, flat baseline, no noise
/// cleanup; the word box is extended to baseline + descender/x-height + ascender (`LSTMRecognizeWord`,
/// int16 truncation), expanded by `kImagePadding` and clipped to the image (`GetRectImage`). (x, y, w, h) top-down.
/// In Tesseract, while the base language's PSM is 8/13, sub-languages with a different PSM recognize this box.
pub fn raw_line_word_box(planes: &[&Gray]) -> Rect {
    single_word_box(planes, 13)
}

/// PSM 8 (single word) / 13 (raw line) / 10 (single character) word crop box; see [`raw_line_word_box`].
pub fn single_word_box(planes: &[&Gray], psm: i32) -> Rect {
    single_word_box_lp(planes, psm, &crate::page::lparams::LayoutParams::default())
}

/// [`single_word_box`], with the language's (base language) layout parameters ([`crate::page::lparams::LayoutParams`]).
pub fn single_word_box_lp(
    planes: &[&Gray],
    psm: i32,
    lp: &crate::page::lparams::LayoutParams,
) -> Rect {
    single_word_unit(planes, psm, lp).0
}

/// [`single_word_box_lp`] and the word itself.
pub(crate) fn single_word_unit(
    planes: &[&Gray],
    psm: i32,
    lp: &crate::page::lparams::LayoutParams,
) -> (Rect, UnitWerd) {
    let (w, h) = planes.first().map_or((0, 0), |p| (p.w, p.h));
    let no_word = |r: Rect| (r, UnitWerd::from_crop(r));
    if w == 0 || h == 0 {
        return no_word((0, 0, w, h));
    }
    let bin = crate::page::outline::Bitmap::from_bools(&binarize(planes), w, h);
    let Some(word) = crate::page::textord::single_word(&bin, psm, lp) else {
        return no_word((0, 0, 0, 0));
    };
    let wb = word.line_box;
    if wb.null_box() {
        return no_word((0, 0, 0, 0));
    }
    let werd = UnitWerd {
        blobs: word.blobs,
        left: word.werd_box.l,
        right: word.werd_box.r,
    };
    let (wi, hi, pad) = (w as i32, h as i32, IMAGE_PADDING as i32);
    // GetRectImage: pad + intersection with the image box (TBOX &=)
    let (l, b, r, t) = (
        (wb.l - pad).max(0),
        (wb.b - pad).max(0),
        (wb.r + pad).min(wi),
        (wb.t + pad).min(hi),
    );
    let crop = if l < r && b < t {
        (
            l as usize,
            (hi - t) as usize,
            (r - l) as usize,
            (t - b) as usize,
        )
    } else {
        (0, 0, 0, 0)
    };
    (crop, werd)
}
