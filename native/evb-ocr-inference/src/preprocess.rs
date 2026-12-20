// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/imagedata.cpp, src/lstm/input.cpp,
// src/lstm/networkio.cpp
//   (C) Copyright 2013, Google Inc.
//   (C) Copyright 2014, Google Inc.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/scale1.c, src/enhance.c, src/pix2.c
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, sections 1 and 2.

//! Line image -> network input. Tesseract ImageData::PreScale + Leptonica pixScale (8 bpp path)
//! + Input::PreparePixInput + NetworkIO::FromPix bit-exact.
//!
//! For color images Leptonica's 32 bpp scaling functions perform per channel the same
//! arithmetic as these 8 bpp functions (`netinput::Pix::scale` uses this).
use crate::act::TRand;
use crate::error::{Error, Result};
use crate::forward::Tensor;
use crate::netinput::{self, Pix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}
impl Gray {
    pub fn new(w: usize, h: usize) -> Self {
        Gray {
            w,
            h,
            data: vec![0; w * h],
        }
    }
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> u8 {
        self.data[y * self.w + x]
    }
    #[inline]
    fn set(&mut self, x: usize, y: usize, v: u8) {
        self.data[y * self.w + x] = v
    }
    pub fn crop(&self, x0: usize, y0: usize, w: usize, h: usize) -> Gray {
        let mut g = Gray::new(w, h);
        for y in 0..h {
            g.data[y * w..(y + 1) * w]
                .copy_from_slice(&self.data[(y0 + y) * self.w + x0..(y0 + y) * self.w + x0 + w]);
        }
        g
    }
    pub fn invert(&self) -> Gray {
        Gray {
            w: self.w,
            h: self.h,
            data: self.data.iter().map(|v| 255 - v).collect(),
        }
    }
}

// ------------------------------------------------------------------ Leptonica pixScale (8 bpp)
pub fn pix_scale(src: &Gray, sx: f32, sy: f32) -> Gray {
    let maxscale = sx.max(sy);
    let sharpfract: f32 = if (maxscale as f64) < 0.7 { 0.2 } else { 0.4 };
    let sharpwidth = if (maxscale as f64) < 0.7 { 1 } else { 2 };
    scale_general(src, sx, sy, sharpfract, sharpwidth)
}

fn scale_general(src: &Gray, sx: f32, sy: f32, sharpfract: f32, sharpwidth: usize) -> Gray {
    if sx == 1.0 && sy == 1.0 {
        return src.clone();
    }
    let maxscale = sx.max(sy);
    let minscale = sx.min(sy);
    if (maxscale as f64) < 0.7 {
        let p2 = if (minscale as f64) < 0.02 {
            scale_smooth(src, sx, sy)
        } else {
            scale_area_map(src, sx, sy)
        };
        if (maxscale as f64) > 0.2 && sharpfract > 0.0 && sharpwidth > 0 {
            unsharp_2d(&p2, sharpwidth, sharpfract)
        } else {
            p2
        }
    } else {
        let p2 = scale_gray_li(src, sx, sy);
        if (maxscale as f64) < 1.4 && sharpfract > 0.0 && sharpwidth > 0 {
            unsharp_2d(&p2, sharpwidth, sharpfract)
        } else {
            p2
        }
    }
}

fn scale_gray_li(src: &Gray, sx: f32, sy: f32) -> Gray {
    if sx == 1.0 && sy == 1.0 {
        return src.clone();
    }
    if sx == 2.0 && sy == 2.0 {
        return scale_nx_li(src, 2);
    }
    if sx == 4.0 && sy == 4.0 {
        return scale_nx_li(src, 4);
    }
    let (ws, hs) = (src.w as i32, src.h as i32);
    let wd = ((sx * ws as f32) as f64 + 0.5) as i32;
    let hd = ((sy * hs as f32) as f64 + 0.5) as i32;
    let mut d = Gray::new(wd as usize, hd as usize);
    // C: scx = 16.f * (l_float32)ws / (l_float32)wd  (entirely float)
    let scx = 16.0f32 * ws as f32 / wd as f32;
    let scy = 16.0f32 * hs as f32 / hd as f32;
    let (wm2, hm2) = (ws - 2, hs - 2);
    // column positions are identical on every line: computed once (same f32 expression)
    let cols: Vec<(i32, i32)> = (0..wd)
        .map(|j| {
            let xpm = (scx * j as f32) as i32;
            (xpm >> 4, xpm & 0x0f)
        })
        .collect();
    let interior_wd = cols.iter().take_while(|&&(xp, _)| xp <= wm2).count();
    let ws_u = src.w;
    let wd_u = wd as usize;
    for i in 0..hd {
        let ypm = (scy * i as f32) as i32;
        let (yp, yf) = (ypm >> 4, ypm & 0x0f);
        let ypu = yp as usize;
        let dst_row = &mut d.data[i as usize * wd_u..(i as usize + 1) * wd_u];
        if yp <= hm2 {
            let r0 = &src.data[ypu * ws_u..(ypu + 1) * ws_u];
            let r1 = &src.data[(ypu + 1) * ws_u..(ypu + 2) * ws_u];
            let wy0 = 16 - yf;
            let wy1 = yf;
            for (dst, &(xp, xf)) in dst_row[..interior_wd].iter_mut().zip(&cols[..interior_wd]) {
                let xpu = xp as usize;
                let wx0 = 16 - xf;
                let top = wx0 * r0[xpu] as i32 + xf * r0[xpu + 1] as i32;
                let bot = wx0 * r1[xpu] as i32 + xf * r1[xpu + 1] as i32;
                *dst = ((wy0 * top + wy1 * bot + 128) >> 8) as u8;
            }
            for (dst, &(xp, _)) in dst_row[interior_wd..].iter_mut().zip(&cols[interior_wd..]) {
                let xpu = xp as usize;
                let v00v = r0[xpu] as i32;
                let v01v = r1[xpu] as i32;
                *dst = ((16 * (wy0 * v00v + wy1 * v01v) + 128) >> 8) as u8;
            }
        } else {
            let r0 = &src.data[ypu * ws_u..(ypu + 1) * ws_u];
            for (dst, &(xp, xf)) in dst_row[..interior_wd].iter_mut().zip(&cols[..interior_wd]) {
                let xpu = xp as usize;
                let wx0 = 16 - xf;
                let top = wx0 * r0[xpu] as i32 + xf * r0[xpu + 1] as i32;
                *dst = ((16 * top + 128) >> 8) as u8;
            }
            for (dst, &(xp, _)) in dst_row[interior_wd..].iter_mut().zip(&cols[interior_wd..]) {
                *dst = r0[xp as usize];
            }
        }
    }
    d
}

/// pixScaleGray2xLI / 4xLI: bilinear with a repeated neighbor at the border, denominator n*n
fn scale_nx_li(src: &Gray, n: usize) -> Gray {
    let (ws, hs) = (src.w, src.h);
    let mut d = Gray::new(ws * n, hs * n);
    let nn = (n * n) as u32;
    for i in 0..hs {
        for j in 0..ws {
            let s1 = src.at(j, i) as u32;
            let s2 = if j + 1 < ws {
                src.at(j + 1, i) as u32
            } else {
                s1
            };
            let (s3, s4) = if i + 1 < hs {
                let s3 = src.at(j, i + 1) as u32;
                (
                    s3,
                    if j + 1 < ws {
                        src.at(j + 1, i + 1) as u32
                    } else {
                        s3
                    },
                )
            } else {
                (s1, s2)
            };
            for a in 0..n {
                for b in 0..n {
                    let (a, b) = (a as u32, b as u32);
                    let n = n as u32;
                    let v =
                        (n - b) * (n - a) * s1 + b * (n - a) * s2 + (n - b) * a * s3 + b * a * s4;
                    d.set(
                        j * n as usize + b as usize,
                        i * n as usize + a as usize,
                        (v / nn) as u8,
                    );
                }
            }
        }
    }
    d
}

fn scale_area_map(src: &Gray, sx: f32, sy: f32) -> Gray {
    if sx == 0.5 && sy == 0.5 {
        return area_map2(src);
    }
    if sx == 0.25 && sy == 0.25 {
        return area_map2(&area_map2(src));
    }
    if sx == 0.125 && sy == 0.125 {
        return area_map2(&area_map2(&area_map2(src)));
    }
    if sx == 0.0625 && sy == 0.0625 {
        return area_map2(&area_map2(&area_map2(&area_map2(src))));
    }
    let (ws, hs) = (src.w as i32, src.h as i32);
    let wd = ((sx * ws as f32) as f64 + 0.5) as i32;
    let hd = ((sy * hs as f32) as f64 + 0.5) as i32;
    if wd < 1 || hd < 1 {
        // Leptonica: "pixd too small" -> NULL; the caller returns ImageTooSmall in the width check
        return Gray::new(wd.max(0) as usize, hd.max(0) as usize);
    }
    let mut d = Gray::new(wd as usize, hd as usize);
    // C: scx = 16.f * (l_float32)ws / (l_float32)wd  (entirely float)
    let scx = 16.0f32 * ws as f32 / wd as f32;
    let scy = 16.0f32 * hs as f32 / hd as f32;
    let (wm2, hm2) = (ws - 2, hs - 2);
    struct AreaCol {
        xup: usize,
        xuf_inv: i32,
        xlp: usize,
        xlf: i32,
        x_span: i32,
        in_bounds: bool,
    }
    let cols: Vec<AreaCol> = (0..wd)
        .map(|j| {
            let xu = (scx * j as f32) as i32;
            let xl = (scx as f64 * (j as f64 + 1.0)) as i32;
            let (xup, xuf, xlp, xlf) = (xu >> 4, xu & 0x0f, xl >> 4, xl & 0x0f);
            let delx = xlp - xup;
            let xuf_inv = 16 - xuf;
            AreaCol {
                xup: xup as usize,
                xuf_inv,
                xlp: xlp as usize,
                xlf,
                x_span: xuf_inv + 16 * (delx - 1) + xlf,
                in_bounds: xlp <= wm2,
            }
        })
        .collect();
    let interior_wd = cols.iter().take_while(|c| c.in_bounds).count();
    let ws_u = src.w;
    let wd_u = wd as usize;
    for i in 0..hd {
        let yu = (scy * i as f32) as i32;
        let yl = (scy as f64 * (i as f64 + 1.0)) as i32;
        let (yup, yuf, ylp, ylf) = (yu >> 4, yu & 0x0f, yl >> 4, yl & 0x0f);
        let dst_row = &mut d.data[i as usize * wd_u..(i as usize + 1) * wd_u];
        let yupu = yup as usize;
        let src_top = &src.data[yupu * ws_u..(yupu + 1) * ws_u];
        if ylp > hm2 {
            for (dst, col) in dst_row.iter_mut().zip(&cols) {
                *dst = src_top[col.xup];
            }
            continue;
        }
        let dely = ylp - yup;
        let ylpu = ylp as usize;
        let yuf_inv = 16 - yuf;
        let y_span = yuf_inv + 16 * (dely - 1) + ylf;
        let src_bot = &src.data[ylpu * ws_u..(ylpu + 1) * ws_u];
        for (dst, col) in dst_row[..interior_wd].iter_mut().zip(&cols[..interior_wd]) {
            let xup = col.xup;
            let xlp = col.xlp;
            let xuf_inv = col.xuf_inv;
            let xlf = col.xlf;
            let area = col.x_span * y_span;
            let v00 = xuf_inv * yuf_inv * src_top[xup] as i32;
            let v10 = xlf * yuf_inv * src_top[xlp] as i32;
            let v01 = xuf_inv * ylf * src_bot[xup] as i32;
            let v11 = xlf * ylf * src_bot[xlp] as i32;
            let mut top_sum = 0i32;
            let mut bot_sum = 0i32;
            for x in xup + 1..xlp {
                top_sum += src_top[x] as i32;
                bot_sum += src_bot[x] as i32;
            }
            let mut left_sum = 0i32;
            let mut right_sum = 0i32;
            let mut mid_sum = 0i32;
            for y in yupu + 1..ylpu {
                let row = &src.data[y * ws_u..(y + 1) * ws_u];
                left_sum += row[xup] as i32;
                right_sum += row[xlp] as i32;
                for &px in &row[xup + 1..xlp] {
                    mid_sum += px as i32;
                }
            }
            let vmid =
                (xuf_inv * left_sum + xlf * right_sum + yuf_inv * top_sum + ylf * bot_sum) << 4;
            let val = (v00 + v01 + v10 + v11 + (mid_sum << 8) + vmid + 128) / area;
            *dst = val as u8;
        }
        for (dst, col) in dst_row[interior_wd..].iter_mut().zip(&cols[interior_wd..]) {
            *dst = src_top[col.xup];
        }
    }
    d
}

/// pixScaleSmooth (8 bpp): exact pixel box average for scale < 0.02
fn scale_smooth(src: &Gray, sx: f32, sy: f32) -> Gray {
    let minscale = sx.min(sy);
    let size = 1.0f32 / minscale;
    let isize = ((size as f64 + 0.5) as i32).clamp(2, 10000) as usize;
    let (ws, hs) = (src.w, src.h);
    if ws < isize || hs < isize {
        let mut d = Gray::new(1, 1);
        if ws > 0 && hs > 0 {
            d.data[0] = src.at(ws / 2, hs / 2);
        }
        return d;
    }
    let wd = (((sx * ws as f32) as f64 + 0.5) as i32).max(1) as usize;
    let hd = (((sy * hs as f32) as f64 + 0.5) as i32).max(1) as usize;
    let norm = 1.0f32 / (isize * isize) as f32;
    let wratio = ws as f32 / wd as f32;
    let hratio = hs as f32 / hd as f32;
    let srow: Vec<usize> = (0..hd)
        .map(|i| ((hratio * i as f32) as usize).min(hs - isize))
        .collect();
    let scol: Vec<usize> = (0..wd)
        .map(|j| ((wratio * j as f32) as usize).min(ws - isize))
        .collect();
    let mut d = Gray::new(wd, hd);
    for (i, &y0) in srow.iter().enumerate() {
        for (j, &x0) in scol.iter().enumerate() {
            let mut val = 0i32;
            for m in 0..isize {
                for n in 0..isize {
                    val += src.at(x0 + n, y0 + m) as i32;
                }
            }
            d.set(j, i, (val as f32 * norm) as i32 as u8);
        }
    }
    d
}

fn area_map2(src: &Gray) -> Gray {
    let (wd, hd) = (src.w / 2, src.h / 2);
    let mut d = Gray::new(wd, hd);
    for i in 0..hd {
        for j in 0..wd {
            let v = src.at(2 * j, 2 * i) as u32
                + src.at(2 * j + 1, 2 * i) as u32
                + src.at(2 * j, 2 * i + 1) as u32
                + src.at(2 * j + 1, 2 * i + 1) as u32;
            d.set(j, i, (v >> 2) as u8);
        }
    }
    d
}

/// pixUnsharpMaskingGray2D (halfwidth 1|2). Written with row slices: horizontal box sum (i32),
/// vertical sum and sharpening per column in C's operation order (f32 accumulation order identical:
/// `acc = f[i-hw] + f[i-hw+1] + ...`), the compiler vectorizes since the columns are independent.
fn unsharp_2d(src: &Gray, hw: usize, fract: f32) -> Gray {
    let (w, h) = (src.w, src.h);
    // pixCopyBorder: template zeroed + border strips from the source
    let mut d = Gray::new(w, h);
    for y in 0..h {
        let (s, o) = (
            &src.data[y * w..(y + 1) * w],
            &mut d.data[y * w..(y + 1) * w],
        );
        if y < hw || y + hw >= h {
            o.copy_from_slice(s);
        } else {
            let e = hw.min(w);
            o[..e].copy_from_slice(&s[..e]);
            let b = w.saturating_sub(hw).max(e);
            o[b..].copy_from_slice(&s[b..]);
        }
    }
    if w < 2 * hw + 1 || h < 2 * hw + 1 {
        return d;
    }
    let mut f = vec![0f32; w * h];
    for i in 0..h {
        let s = &src.data[i * w..(i + 1) * w];
        let fr = &mut f[i * w + hw..i * w + w - hw];
        if hw == 1 {
            for (o, t) in fr.iter_mut().zip(s.windows(3)) {
                *o = (t[0] as i32 + t[1] as i32 + t[2] as i32) as f32;
            }
        } else {
            for (o, t) in fr.iter_mut().zip(s.windows(5)) {
                *o = (t[0] as i32 + t[1] as i32 + t[2] as i32 + t[3] as i32 + t[4] as i32) as f32;
            }
        }
    }
    let norm: f32 = if hw == 1 {
        (1.0f64 / 9.0) as f32
    } else {
        (1.0f64 / 25.0) as f32
    };
    let inner_w = w - 2 * hw;
    if hw == 1 {
        for i in 1..h - 1 {
            let r0 = &f[(i - 1) * w + 1..(i - 1) * w + 1 + inner_w];
            let r1 = &f[i * w + 1..i * w + 1 + inner_w];
            let r2 = &f[(i + 1) * w + 1..(i + 1) * w + 1 + inner_w];
            let s = &src.data[i * w + 1..i * w + 1 + inner_w];
            let o = &mut d.data[i * w + 1..i * w + 1 + inner_w];
            for j in 0..inner_w {
                let acc = (r0[j] + r1[j]) + r2[j];
                let val = norm * acc;
                let sval = s[j] as i32;
                let t = sval as f32 + fract * (sval as f32 - val);
                let ival = ((t as f64) + 0.5) as i32;
                o[j] = ival.clamp(0, 255) as u8;
            }
        }
    } else {
        for i in hw..h - hw {
            let r0 = &f[(i - 2) * w + hw..(i - 2) * w + hw + inner_w];
            let r1 = &f[(i - 1) * w + hw..(i - 1) * w + hw + inner_w];
            let r2 = &f[i * w + hw..i * w + hw + inner_w];
            let r3 = &f[(i + 1) * w + hw..(i + 1) * w + hw + inner_w];
            let r4 = &f[(i + 2) * w + hw..(i + 2) * w + hw + inner_w];
            let s = &src.data[i * w + hw..i * w + hw + inner_w];
            let o = &mut d.data[i * w + hw..i * w + hw + inner_w];
            for j in 0..inner_w {
                let acc = (((r0[j] + r1[j]) + r2[j]) + r3[j]) + r4[j];
                let val = norm * acc;
                let sval = s[j] as i32;
                let t = sval as f32 + fract * (sval as f32 - val);
                let ival = ((t as f64) + 0.5) as i32;
                o[j] = ival.clamp(0, 255) as u8;
            }
        }
    }
    d
}

// ------------------------------------------------------------------ Tesseract side
pub struct Prepared {
    pub input: Tensor,
    /// ImageData::PreScale im_factor (for box coordinates)
    pub scale: f32,
}

/// Input::PrepareLSTMInputs (PreScale + minimum size check) + PreparePixInput + NetworkIO::FromPix,
/// for the 2D grayscale network (height `target_height`, variable width); the general shapes are in `netinput`.
pub fn prepare(
    img: &Gray,
    target_height: usize,
    min_width: usize,
    int_mode: bool,
    rng: &mut TRand,
) -> Result<Prepared> {
    if img.w == 0 || img.h == 0 {
        return Err(Error::EmptyImage { w: img.w, h: img.h });
    }
    let (scaled, scale) = netinput::pre_scale(&Pix::Gray(img.clone()), target_height);
    if scaled.w() < min_width || scaled.h() < min_width {
        return Err(Error::ImageTooSmall {
            w: img.w,
            h: img.h,
            scaled_w: scaled.w(),
            min_width,
        });
    }
    let input = netinput::prepare_pix_input(&scaled, (target_height, 0, 1), int_mode, rng)?;
    Ok(Prepared { input, scale })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_gray(w: usize, h: usize) -> Gray {
        let mut data = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                data[y * w + x] = ((x * 37 + y * 53 + (x ^ y) * 11) % 256) as u8;
            }
        }
        Gray { w, h, data }
    }

    fn scale_gray_li_ref(src: &Gray, sx: f32, sy: f32) -> Gray {
        let (ws, hs) = (src.w as i32, src.h as i32);
        let wd = ((sx * ws as f32) as f64 + 0.5) as i32;
        let hd = ((sy * hs as f32) as f64 + 0.5) as i32;
        let mut d = Gray::new(wd as usize, hd as usize);
        let scx = 16.0f32 * ws as f32 / wd as f32;
        let scy = 16.0f32 * hs as f32 / hd as f32;
        let (wm2, hm2) = (ws - 2, hs - 2);
        let g = |x: i32, y: i32| src.at(x as usize, y as usize) as i32;
        for i in 0..hd {
            let ypm = (scy * i as f32) as i32;
            let (yp, yf) = (ypm >> 4, ypm & 0x0f);
            for j in 0..wd {
                let xpm = (scx * j as f32) as i32;
                let (xp, xf) = (xpm >> 4, xpm & 0x0f);
                let v00v = g(xp, yp);
                let (v01v, v10v, v11v) = if xp > wm2 || yp > hm2 {
                    if yp > hm2 && xp <= wm2 {
                        let v10 = g(xp + 1, yp);
                        (v00v, v10, v10)
                    } else if xp > wm2 && yp <= hm2 {
                        let v01 = g(xp, yp + 1);
                        (v01, v00v, v01)
                    } else {
                        (v00v, v00v, v00v)
                    }
                } else {
                    (g(xp, yp + 1), g(xp + 1, yp), g(xp + 1, yp + 1))
                };
                let v00 = (16 - xf) * (16 - yf) * v00v;
                let v10 = xf * (16 - yf) * v10v;
                let v01 = (16 - xf) * yf * v01v;
                let v11 = xf * yf * v11v;
                d.set(
                    j as usize,
                    i as usize,
                    ((v00 + v01 + v10 + v11 + 128) / 256) as u8,
                );
            }
        }
        d
    }

    fn scale_area_map_ref(src: &Gray, sx: f32, sy: f32) -> Gray {
        let (ws, hs) = (src.w as i32, src.h as i32);
        let wd = ((sx * ws as f32) as f64 + 0.5) as i32;
        let hd = ((sy * hs as f32) as f64 + 0.5) as i32;
        let mut d = Gray::new(wd as usize, hd as usize);
        let scx = 16.0f32 * ws as f32 / wd as f32;
        let scy = 16.0f32 * hs as f32 / hd as f32;
        let (wm2, hm2) = (ws - 2, hs - 2);
        let g = |x: i32, y: i32| src.at(x as usize, y as usize) as i32;
        for i in 0..hd {
            let yu = (scy * i as f32) as i32;
            let yl = (scy as f64 * (i as f64 + 1.0)) as i32;
            let (yup, yuf, ylp, ylf) = (yu >> 4, yu & 0x0f, yl >> 4, yl & 0x0f);
            let dely = ylp - yup;
            for j in 0..wd {
                let xu = (scx * j as f32) as i32;
                let xl = (scx as f64 * (j as f64 + 1.0)) as i32;
                let (xup, xuf, xlp, xlf) = (xu >> 4, xu & 0x0f, xl >> 4, xl & 0x0f);
                let delx = xlp - xup;
                if xlp > wm2 || ylp > hm2 {
                    d.set(j as usize, i as usize, g(xup, yup) as u8);
                    continue;
                }
                let area =
                    ((16 - xuf) + 16 * (delx - 1) + xlf) * ((16 - yuf) + 16 * (dely - 1) + ylf);
                let v00 = (16 - xuf) * (16 - yuf) * g(xup, yup);
                let v10 = xlf * (16 - yuf) * g(xlp, yup);
                let v01 = (16 - xuf) * ylf * g(xup, yup + dely);
                let v11 = xlf * ylf * g(xlp, yup + dely);
                let mut vin = 0;
                for k in 1..dely {
                    for m in 1..delx {
                        vin += 256 * g(xup + m, yup + k);
                    }
                }
                let mut vmid = 0;
                for k in 1..dely {
                    vmid += (16 - xuf) * 16 * g(xup, yup + k);
                }
                for k in 1..dely {
                    vmid += xlf * 16 * g(xlp, yup + k);
                }
                for m in 1..delx {
                    vmid += 16 * (16 - yuf) * g(xup + m, yup);
                }
                for m in 1..delx {
                    vmid += 16 * ylf * g(xup + m, yup + dely);
                }
                let val = (v00 + v01 + v10 + v11 + vin + vmid + 128) / area;
                d.set(j as usize, i as usize, val as u8);
            }
        }
        d
    }

    #[test]
    fn scale_and_unsharp_match_reference() {
        let src = synth_gray(113, 67);
        for &(sx, sy) in &[(0.83f32, 0.83f32), (1.31, 1.31), (1.75, 0.91)] {
            assert_eq!(scale_gray_li(&src, sx, sy), scale_gray_li_ref(&src, sx, sy));
        }
        for &(sx, sy) in &[(0.33f32, 0.33f32), (0.61, 0.47), (0.19, 0.68)] {
            assert_eq!(
                scale_area_map(&src, sx, sy),
                scale_area_map_ref(&src, sx, sy)
            );
        }
        // Check unsharp_2d for both hw=1 and hw=2 on tiny and normal dimensions.
        for &(w, h) in &[(3usize, 3usize), (5, 5), (31, 19)] {
            let g = synth_gray(w, h);
            for &(hw, fract) in &[(1usize, 0.2f32), (2, 0.4)] {
                let got = unsharp_2d(&g, hw, fract);
                assert_eq!((got.w, got.h), (w, h));
                if w > 2 * hw && h > 2 * hw {
                    let norm = if hw == 1 {
                        (1.0f64 / 9.0) as f32
                    } else {
                        (1.0f64 / 25.0) as f32
                    };
                    for i in hw..h - hw {
                        for j in hw..w - hw {
                            let mut acc = 0.0f32;
                            for dy in 0..=2 * hw {
                                let y = i + dy - hw;
                                let mut row_sum = 0i32;
                                for dx in 0..=2 * hw {
                                    row_sum += g.at(j + dx - hw, y) as i32;
                                }
                                acc += row_sum as f32;
                            }
                            let sval = g.at(j, i) as i32;
                            let t = sval as f32 + fract * (sval as f32 - norm * acc);
                            let expected = (((t as f64) + 0.5) as i32).clamp(0, 255) as u8;
                            assert_eq!(got.at(j, i), expected);
                        }
                    }
                }
            }
        }
    }
}
