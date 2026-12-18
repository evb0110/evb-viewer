// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccmain/thresholder.cpp
//   (C) Copyright 2008, Google Inc.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/binarize.c, src/pixtiling.c, src/convolve.c, src/numafunc2.c,
// src/pix4.c and related files listed in NOTICE
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, sections 1 and 2.

//! Binarization (Tesseract `thresholding_method`): 0 = Tesseract Otsu (`OtsuThresholdRectToPix`,
//! `layout::binarize`), 1 = LeptonicaOtsu (`pixOtsuAdaptiveThreshold`), 2 = Sauvola
//! (`pixSauvolaBinarizeTiled`). thresholder.cpp `ImageThresholder::Threshold` and Leptonica 1.87
//! (binarize.c, pixtiling.c, convolve.c, numafunc2.c, pix4.c) bit-exact port; pixel-for-pixel identical to Tesseract.
//!
//! Input: methods 1 and 2 run on a gray image (`GetPixRectGrey`: a color image
//! is converted to gray with `pixConvertRGBToLuminance` = `Pix::to_gray`); method 0 applies
//! Otsu per channel on a color image. Sauvola falls back to LeptonicaOtsu if an image side is shorter than 7 pixels (as in Tesseract).
//! There is no special handling for inverted colors (light text on dark background): in methods 1/2 dark pixels become black
//! (the same in Tesseract; inverted lines are recognized by the LSTM inverted-color retry).
//!
//! Leptonica floating-point operations are emulated with clang FMA fusion (`mul_add`, per disassembly).

use super::outline::Bitmap;
use crate::act::ContractFma;
use crate::image::ImageRef;
use crate::netinput::Pix;
use crate::preprocess::Gray;

/// Tesseract `thresholding_method`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThresholdMethod {
    #[default]
    Otsu = 0,
    LeptonicaOtsu = 1,
    Sauvola = 2,
}

impl ThresholdMethod {
    pub fn from_i32(v: i32) -> Option<ThresholdMethod> {
        match v {
            0 => Some(ThresholdMethod::Otsu),
            1 => Some(ThresholdMethod::LeptonicaOtsu),
            2 => Some(ThresholdMethod::Sauvola),
            _ => None,
        }
    }
}

/// Tesseract `thresholding_*` parameters (defaults identical to tesseractclass.cpp).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThresholdParams {
    pub method: ThresholdMethod,
    /// `thresholding_window_size` (dpi ratio; Sauvola window size)
    pub window_size: f64,
    /// `thresholding_kfactor` (Sauvola k)
    pub kfactor: f64,
    /// `thresholding_tile_size` (dpi ratio; LeptonicaOtsu tile size)
    pub tile_size: f64,
    /// `thresholding_smooth_kernel_size` (dpi ratio)
    pub smooth_kernel_size: f64,
    /// `thresholding_score_fraction`
    pub score_fraction: f64,
    /// Input 1 bpp (Leptonica binary PIX; even if palettized): `ImageThresholder` does not threshold, it copies
    /// the raw bits (`pix_channels_ == 0`). The image must have been converted to gray 0/255 with [`crate::io::Image::to_pix`]
    /// (bit 1 -> 0): a binary image has `gray == 0` (Otsu's majority-based inversion is not applied).
    pub binary_input: bool,
}

impl Default for ThresholdParams {
    fn default() -> Self {
        ThresholdParams {
            method: ThresholdMethod::Otsu,
            window_size: 0.33,
            kfactor: 0.34,
            tile_size: 0.33,
            smooth_kernel_size: 0.0,
            score_fraction: 0.1,
            binary_input: false,
        }
    }
}

/// `kMinCredibleResolution` / `kMaxCredibleResolution`
pub const MIN_CREDIBLE_RESOLUTION: i32 = 70;
pub const MAX_CREDIBLE_RESOLUTION: i32 = 2400;

/// Resolution used by `TessBaseAPI::Threshold` for thresholding: `user_defined_dpi` if provided (even out of
/// range), otherwise the image dpi; 70 if unknown/implausible (0, <70, >2400).
pub fn effective_dpi(image_dpi: i32, user_dpi: i32) -> i32 {
    if user_dpi != 0 {
        user_dpi
    } else if !(MIN_CREDIBLE_RESOLUTION..=MAX_CREDIBLE_RESOLUTION).contains(&image_dpi) {
        MIN_CREDIBLE_RESOLUTION
    } else {
        image_dpi
    }
}

/// Binarizes the image like Tesseract (1 = black). `dpi`: the result of [`effective_dpi`] (Tesseract `yres_`).
pub fn threshold(pix: &Pix, dpi: i32, p: &ThresholdParams) -> Bitmap {
    threshold_ref(pix.into(), dpi, p)
}

/// [`threshold`] on a borrowed image (a gray image is not copied).
pub fn threshold_ref(img: ImageRef<'_>, dpi: i32, p: &ThresholdParams) -> Bitmap {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let gray = img.as_gray_parts();
    if p.binary_input
        && let Some((_, _, gdata)) = gray
    {
        return Bitmap {
            w,
            h,
            data: gdata.iter().map(|&v| (v == 0) as u8).collect(),
        };
    }
    match p.method {
        ThresholdMethod::Otsu => otsu_page(img),
        ThresholdMethod::LeptonicaOtsu | ThresholdMethod::Sauvola => match gray {
            Some((gw, gh, gdata)) => threshold_gray_slice(gw, gh, gdata, dpi, p),
            None => {
                let g = img.to_gray_owned();
                threshold_gray_slice(g.w, g.h, &g.data, dpi, p)
            }
        },
    }
}

/// Method 0 (`layout::binarize` on the channel planes, `OtsuThresholdRectToPix`) without separate planes:
/// per-channel histograms of the (interleaved) pixels in parallel row blocks (integer sums), then the
/// same thresholds and per-channel lookup tables (black if any informative channel says black), rows
/// produced in parallel.
fn otsu_page(img: ImageRef<'_>) -> Bitmap {
    let (w, h, nch, data) = img.as_parts();
    let stride = w * nch;
    const ROWS: usize = 128;
    let blocks: Vec<usize> = (0..h.div_ceil(ROWS)).collect();
    let parts = super::par::map(&blocks, 2, |&b| {
        let rows = &data[b * ROWS * stride..((b + 1) * ROWS).min(h) * stride];
        if nch == 1 {
            vec![crate::layout::histogram(rows)]
        } else {
            let mut hs = vec![[0i32; 256]; 3];
            for px in rows.chunks_exact(3) {
                hs[0][px[0] as usize] += 1;
                hs[1][px[1] as usize] += 1;
                hs[2][px[2] as usize] += 1;
            }
            hs
        }
    });
    let mut hists = vec![[0i32; 256]; nch];
    for part in parts {
        for (acc, hh) in hists.iter_mut().zip(part) {
            for (a, v) in acc.iter_mut().zip(hh) {
                *a += v;
            }
        }
    }
    let th = crate::layout::otsu_threshold_hist(&hists);
    // black: (v > t) == (hi == 0) per informative channel (hi >= 0)
    let luts: Vec<[u8; 256]> = th
        .iter()
        .map(|&(t, hi)| std::array::from_fn(|v| (hi >= 0 && ((v as i32 > t) == (hi == 0))) as u8))
        .collect();
    super::lept::new_rows_par(w as i32, h as i32, 256, |y0, out| {
        if w == 0 {
            return;
        }
        for (k, orow) in out.chunks_exact_mut(w).enumerate() {
            let srow = &data[(y0 + k) * stride..(y0 + k + 1) * stride];
            if nch == 1 {
                let l = &luts[0];
                for (o, &v) in orow.iter_mut().zip(srow) {
                    *o = l[v as usize];
                }
            } else {
                let (l0, l1, l2) = (&luts[0], &luts[1], &luts[2]);
                for (o, px) in orow.iter_mut().zip(srow.chunks_exact(3)) {
                    *o = l0[px[0] as usize] | l1[px[1] as usize] | l2[px[2] as usize];
                }
            }
        }
    })
}

/// Methods 1/2 on a gray image (`ImageThresholder::Threshold`).
pub fn threshold_gray(g: &Gray, dpi: i32, p: &ThresholdParams) -> Bitmap {
    threshold_gray_slice(g.w, g.h, &g.data, dpi, p)
}

fn threshold_gray_slice(
    gw: usize,
    gh: usize,
    gdata: &[u8],
    dpi: i32,
    p: &ThresholdParams,
) -> Bitmap {
    let (pix_w, pix_h) = (gw as i32, gh as i32);
    let yres = dpi;
    if p.method == ThresholdMethod::Sauvola && pix_w > 6 && pix_h > 6 {
        let mut window_size = (p.window_size * yres as f64) as i32;
        window_size = window_size.max(7);
        window_size = window_size.min(if pix_w < pix_h { pix_w - 3 } else { pix_h - 3 });
        let half = window_size / 2;
        let mut nx = 1.max((pix_w + 125) / 250);
        let mut ny = 1.max((pix_h + 125) / 250);
        let (xrat, yrat) = (pix_w / nx, pix_h / ny);
        if xrat < half + 2 {
            nx = pix_w / (half + 2);
        }
        if yrat < half + 2 {
            ny = pix_h / (half + 2);
        }
        let kfactor = p.kfactor.max(0.0);
        sauvola_binarize_tiled_slice(gw, gh, gdata, half, kfactor as f32, nx, ny)
            .unwrap_or_else(|| Bitmap::new(pix_w, pix_h))
    } else {
        let tile_size = ((p.tile_size * yres as f64) as i32).max(16);
        let smooth = (p.smooth_kernel_size.max(0.0) * yres as f64) as i32;
        let half_smooth = smooth / 2;
        otsu_adaptive_threshold_slice(
            gw,
            gh,
            gdata,
            tile_size,
            tile_size,
            half_smooth,
            half_smooth,
            p.score_fraction as f32,
        )
    }
}

// ------------------------------------------------------------------ LeptonicaOtsu
/// pixtiling.c: [x0, x1) x [y0, y1) for tile (i, j) (non-overlapping)
fn tile_span(n: i32, total: i32, idx: i32) -> (i32, i32) {
    let t = total / n;
    let start = idx * t;
    let len = if n == 1 {
        total
    } else if idx == n - 1 {
        total - t * (n - 1)
    } else {
        t
    };
    (start, start + len)
}

/// `pixOtsuAdaptiveThreshold` (binary output)
pub fn otsu_adaptive_threshold(
    g: &Gray,
    sx: i32,
    sy: i32,
    smoothx: i32,
    smoothy: i32,
    scorefract: f32,
) -> Bitmap {
    otsu_adaptive_threshold_slice(g.w, g.h, &g.data, sx, sy, smoothx, smoothy, scorefract)
}

#[allow(clippy::too_many_arguments)]
fn otsu_adaptive_threshold_slice(
    gw: usize,
    gh: usize,
    gdata: &[u8],
    sx: i32,
    sy: i32,
    smoothx: i32,
    smoothy: i32,
    scorefract: f32,
) -> Bitmap {
    let (w, h) = (gw as i32, gh as i32);
    let mut out = Bitmap::new(w, h);
    if w == 0 || h == 0 {
        return out;
    }
    let nx = 1.max(w / sx);
    let ny = 1.max(h / sy);
    let smoothx = smoothx.min((nx - 1) / 2);
    let smoothy = smoothy.min((ny - 1) / 2);
    let mut th = vec![0u8; (nx * ny) as usize];
    for i in 0..ny {
        let (y0, y1) = tile_span(ny, h, i);
        for j in 0..nx {
            let (x0, x1) = tile_span(nx, w, j);
            let mut hist = [0f32; 256];
            for y in y0..y1 {
                let row = &gdata[(y * w) as usize..(y * w + w) as usize];
                for &v in &row[x0 as usize..x1 as usize] {
                    hist[v as usize] += 1.0;
                }
            }
            th[(i * nx + j) as usize] = split_distribution(&hist, scorefract) as u8;
        }
    }
    if smoothx > 0 || smoothy > 0 {
        th = blockconv_gray(&th, nx, ny, smoothx, smoothy);
    }
    for i in 0..ny {
        let (y0, y1) = tile_span(ny, h, i);
        for j in 0..nx {
            let (x0, x1) = tile_span(nx, w, j);
            let t = th[(i * nx + j) as usize] as i32;
            for y in y0..y1 {
                for x in x0..x1 {
                    if (gdata[(y * w + x) as usize] as i32) < t {
                        out.data[(y * w + x) as usize] = 1;
                    }
                }
            }
        }
    }
    out
}

/// `numaSplitDistribution` (histogram, 256 buckets): threshold (bestsplit + 1)
fn split_distribution(na: &[f32; 256], scorefract: f32) -> i32 {
    let n = na.len() as i32;
    let mut sum = 0f32;
    for &v in na.iter() {
        sum += v;
    }
    if sum <= 0.0 {
        return 0;
    }
    let norm = 4.0f32 / ((n - 1) as f32 * (n - 1) as f32);
    // numaGetHistogramStats (startx 0, deltax 1): mean
    let (mut s, mut moment) = (0f32, 0f32);
    for (i, &y) in na.iter().enumerate() {
        let x = (i as f32).fma_c(1.0, 0.0);
        s += y;
        moment = x.fma_c(y, moment);
    }
    let mut ave2prev = if s == 0.0 { 0.0 } else { moment / s };
    let mut ave1prev = 0f32;
    let mut num1prev = 0f32;
    let mut num2prev = sum;
    let mut maxindex = n / 2;
    let mut maxscore = 0f32;
    let mut nascore = [0f32; 256];
    for i in 0..n as usize {
        let val = na[i];
        let fi = i as f32;
        let num1 = num1prev + val;
        let ave1 = if num1 == 0.0 {
            ave1prev
        } else {
            num1prev.fma_c(ave1prev, val * fi) / num1
        };
        let num2 = num2prev - val;
        let ave2 = if num2 == 0.0 {
            ave2prev
        } else {
            num2prev.fma_c(ave2prev, -(val * fi)) / num2
        };
        let fract1 = num1 / sum;
        let d = ave2 - ave1;
        let score = d * (d * (norm * (fract1 * (1.0 - fract1))));
        nascore[i] = score;
        if score > maxscore {
            maxscore = score;
            maxindex = i as i32;
        }
        num1prev = num1;
        num2prev = num2;
        ave1prev = ave1;
        ave2prev = ave2;
    }
    let minscore = (1.0f32 - scorefract) * maxscore;
    let mut i = maxindex - 1;
    while i >= 0 {
        if nascore[i as usize] < minscore {
            break;
        }
        i -= 1;
    }
    let minrange = i + 1;
    let mut i = maxindex + 1;
    while i < n {
        if nascore[i as usize] < minscore {
            break;
        }
        i += 1;
    }
    let maxrange = i - 1;
    let mut minval = na[minrange as usize];
    let mut bestsplit = minrange;
    for i in minrange + 1..=maxrange {
        let v = na[i as usize];
        if v < minval {
            minval = v;
            bestsplit = i;
        }
    }
    255.min(bestsplit + 1)
}

/// `pixBlockconv` / `pixBlockconvGray` (8 bpp, edge-normalized)
fn blockconv_gray(src: &[u8], w: i32, h: i32, wc: i32, hc: i32) -> Vec<u8> {
    if wc <= 0 || hc <= 0 {
        return src.to_vec();
    }
    let (mut wc, mut hc) = (wc, hc);
    if w < 2 * wc + 1 || h < 2 * hc + 1 {
        wc = wc.min((w - 1) / 2);
        hc = hc.min((h - 1) / 2);
    }
    if wc == 0 || hc == 0 {
        return src.to_vec();
    }
    // pixBlockconvAccum
    let acc = accum_u32(src, w, h);
    let a = |i: i32, j: i32| acc[(i * w + j) as usize];
    let mut d = vec![0u8; (w * h) as usize];
    let (wmwc, hmhc) = (w - wc, h - hc);
    if wmwc <= 0 || hmhc <= 0 {
        return d;
    }
    let (fwc, fhc) = (2 * wc + 1, 2 * hc + 1);
    let norm = (1.0f64 / (fwc as f32 * fhc as f32) as f64) as f32;
    for i in 0..h {
        let imin = (i - 1 - hc).max(0);
        let imax = (i + hc).min(h - 1);
        for j in 0..w {
            let jmin = (j - 1 - wc).max(0);
            let jmax = (j + wc).min(w - 1);
            let val = a(imax, jmax)
                .wrapping_sub(a(imax, jmin))
                .wrapping_add(a(imin, jmin))
                .wrapping_sub(a(imin, jmax));
            d[(i * w + j) as usize] = (((norm * val as f32) as f64 + 0.5) as i32) as u8;
        }
    }
    let fix = |d: &mut Vec<u8>, i: i32, j: i32, f: &dyn Fn(f32) -> f32| {
        let v = d[(i * w + j) as usize] as f32;
        d[(i * w + j) as usize] = (f(v).min(255.0) as i32) as u8;
    };
    for i in 0..=hc {
        let hn = 1.max(hc + i);
        let normh = fhc as f32 / hn as f32;
        for j in 0..=wc {
            let wn = 1.max(wc + j);
            let normw = fwc as f32 / wn as f32;
            fix(&mut d, i, j, &|v| v * normh * normw);
        }
        for j in wc + 1..wmwc {
            fix(&mut d, i, j, &|v| v * normh);
        }
        for j in wmwc..w {
            let wn = wc + w - j;
            let normw = fwc as f32 / wn as f32;
            fix(&mut d, i, j, &|v| v * normh * normw);
        }
    }
    for i in hmhc..h {
        let hn = hc + h - i;
        let normh = fhc as f32 / hn as f32;
        for j in 0..=wc {
            let wn = wc + j;
            let normw = fwc as f32 / wn as f32;
            fix(&mut d, i, j, &|v| v * normh * normw);
        }
        for j in wc + 1..wmwc {
            fix(&mut d, i, j, &|v| v * normh);
        }
        for j in wmwc..w {
            let wn = wc + w - j;
            let normw = fwc as f32 / wn as f32;
            fix(&mut d, i, j, &|v| v * normh * normw);
        }
    }
    for i in hc + 1..hmhc {
        for j in 0..=wc {
            let wn = wc + j;
            let normw = fwc as f32 / wn as f32;
            fix(&mut d, i, j, &|v| v * normw);
        }
        for j in wmwc..w {
            let wn = wc + w - j;
            let normw = fwc as f32 / wn as f32;
            fix(&mut d, i, j, &|v| v * normw);
        }
    }
    d
}

/// `pixBlockconvAccum` (8 bpp): inclusive prefix sums (u32, overflow wrapping)
fn accum_u32(src: &[u8], w: i32, h: i32) -> Vec<u32> {
    let (w, h) = (w as usize, h as usize);
    let mut a = vec![0u32; w * h];
    for i in 0..h {
        for j in 0..w {
            let v = src[i * w + j] as u32;
            a[i * w + j] = match (i, j) {
                (0, 0) => v,
                (0, _) => a[j - 1].wrapping_add(v),
                (_, 0) => v.wrapping_add(a[(i - 1) * w]),
                _ => v
                    .wrapping_add(a[i * w + j - 1])
                    .wrapping_add(a[(i - 1) * w + j])
                    .wrapping_sub(a[(i - 1) * w + j - 1]),
            };
        }
    }
    a
}

// ------------------------------------------------------------------ Sauvola
/// `pixSauvolaBinarizeTiled` (binary output). None = Leptonica returns an error (Tesseract counts thresholding as failed).
pub fn sauvola_binarize_tiled(
    g: &Gray,
    whsize: i32,
    factor: f32,
    nx: i32,
    ny: i32,
) -> Option<Bitmap> {
    sauvola_binarize_tiled_slice(g.w, g.h, &g.data, whsize, factor, nx, ny)
}

fn sauvola_binarize_tiled_slice(
    gw: usize,
    gh: usize,
    gdata: &[u8],
    whsize: i32,
    factor: f32,
    nx: i32,
    ny: i32,
) -> Option<Bitmap> {
    let (w, h) = (gw as i32, gh as i32);
    if whsize < 2 || w < 2 * whsize + 3 || h < 2 * whsize + 3 || factor < 0.0 {
        return None;
    }
    let (mut nx, mut ny) = (nx, ny);
    let mut d = Bitmap::new(w, h);
    let mut scratch = SauvolaScratch::default();
    if nx <= 1 && ny <= 1 {
        // pixSauvolaBinarize(addborder = 1): whole image, mirrored border
        sauvola_region(
            gw,
            gh,
            gdata,
            whsize,
            factor,
            0,
            0,
            w,
            h,
            &mut d,
            &mut scratch,
        );
        return Some(d);
    }
    let (xrat, yrat) = (w / nx, h / ny);
    if xrat < whsize + 2 {
        nx = w / (whsize + 2);
    }
    if yrat < whsize + 2 {
        ny = h / (whsize + 2);
    }
    if nx <= 1 && ny <= 1 {
        sauvola_region(
            gw,
            gh,
            gdata,
            whsize,
            factor,
            0,
            0,
            w,
            h,
            &mut d,
            &mut scratch,
        );
        return Some(d);
    }
    // pixTilingCreate(nx, ny, overlap whsize + 1): tile inner regions; overlap is the mirrored border
    let nx = nx.max(1);
    let ny = ny.max(1);
    for i in 0..ny {
        let (y0, y1) = tile_span(ny, h, i);
        for j in 0..nx {
            let (x0, x1) = tile_span(nx, w, j);
            sauvola_region(
                gw,
                gh,
                gdata,
                whsize,
                factor,
                x0,
                y0,
                x1,
                y1,
                &mut d,
                &mut scratch,
            );
        }
    }
    Some(d)
}

#[derive(Default)]
struct SauvolaScratch {
    pad: Vec<u8>,
    acc: Vec<u32>,
    accsq: Vec<f64>,
}

/// Sauvola for the inner region [x0,x1) x [y0,y1): the window is mirrored at image borders (pixAddMirroredBorder;
/// real pixels if the tile overlap is inside the image).
#[allow(clippy::too_many_arguments)]
fn sauvola_region(
    gw: usize,
    gh: usize,
    gdata: &[u8],
    whsize: i32,
    factor: f32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    out: &mut Bitmap,
    scratch: &mut SauvolaScratch,
) {
    let (w, h) = (gw as i32, gh as i32);
    let b = whsize + 1;
    // expanded region: [x0-b, x1+b) x [y0-b, y1+b), mirrored
    let (pw, ph) = (x1 - x0 + 2 * b, y1 - y0 + 2 * b);
    let mirror = |v: i32, n: i32| {
        if v < 0 {
            -1 - v
        } else if v >= n {
            2 * n - 1 - v
        } else {
            v
        }
    };
    let (pwu, phu) = (pw as usize, ph as usize);
    let n = pwu * phu;
    scratch.pad.resize(n, 0);
    let pad = &mut scratch.pad;
    for py in 0..ph {
        let sy = mirror(y0 - b + py, h);
        for px in 0..pw {
            let sx = mirror(x0 - b + px, w);
            pad[(py * pw + px) as usize] = gdata[(sy * w + sx) as usize];
        }
    }
    scratch.acc.resize(n, 0);
    let acc = &mut scratch.acc;
    scratch.accsq.resize(n, 0.0);
    let accsq = &mut scratch.accsq;
    for i in 0..phu {
        for j in 0..pwu {
            let idx = i * pwu + j;
            let vu = pad[idx] as u32;
            let v = vu as f64;
            let vv = v * v;
            match (i, j) {
                (0, 0) => {
                    acc[idx] = vu;
                    accsq[idx] = vv;
                }
                (0, _) => {
                    acc[idx] = acc[j - 1].wrapping_add(vu);
                    accsq[idx] = accsq[j - 1] + vv;
                }
                (_, 0) => {
                    acc[idx] = vu.wrapping_add(acc[(i - 1) * pwu]);
                    accsq[idx] = accsq[(i - 1) * pwu] + vv;
                }
                _ => {
                    let prev_row = (i - 1) * pwu;
                    acc[idx] = vu
                        .wrapping_add(acc[idx - 1])
                        .wrapping_add(acc[prev_row + j])
                        .wrapping_sub(acc[prev_row + j - 1]);
                    accsq[idx] =
                        accsq[idx - 1] + accsq[prev_row + j] - accsq[prev_row + j - 1] + vv;
                }
            }
        }
    }
    let wincr = (2 * whsize + 1) as usize;
    let hincr = wincr;
    // pixWindowedMean normu (float), pixWindowedMeanSquare normu (double)
    let normf = (1.0f64 / (wincr as f32 * hincr as f32) as f64) as f32;
    let normd = 1.0f64 / (wincr as f32 * hincr as f32) as f64;
    let factor_d = factor as f64;
    let (wd, hd) = ((pw - 2 * b) as usize, (ph - 2 * b) as usize);
    for i in 0..hd {
        for j in 0..wd {
            let (r1, r2) = (i, i + hincr);
            let (c1, c2) = (j, j + wincr);
            let s = acc[r2 * pwu + c2]
                .wrapping_sub(acc[r2 * pwu + c1])
                .wrapping_sub(acc[r1 * pwu + c2])
                .wrapping_add(acc[r1 * pwu + c1]);
            let mv = ((normf * s as f32) as i32) as u8 as i32;
            let sq = accsq[r2 * pwu + c2] - accsq[r2 * pwu + c1] - accsq[r1 * pwu + c2]
                + accsq[r1 * pwu + c1];
            let ms = normd.fma_c(sq, 0.5) as u32 as i64;
            let var = ms - (mv * mv) as i64;
            let sd = (var as f32).sqrt();
            let t = 1.0 - sd as f64 / 128.0;
            let thresh = (mv as f64 * (-factor_d).fma_c(t, 1.0)) as i32;
            let thresh = thresh as u8 as i32;
            let (x, y) = (x0 + j as i32, y0 + i as i32);
            let vals = gdata[(y * w + x) as usize] as i32;
            if vals < thresh {
                out.data[(y * w + x) as usize] = 1;
            }
        }
    }
}
