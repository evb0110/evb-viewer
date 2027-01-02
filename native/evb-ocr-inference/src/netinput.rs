// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/lstm/input.cpp, src/ccstruct/imagedata.cpp,
// src/lstm/networkio.cpp
//   (C) Copyright 2014, Google Inc.
//   (C) Copyright 2013, Google Inc.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/scale1.c, src/pixconv.c, src/pix2.c
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, sections 1 and 2.

//! Generic network-input preparation: color (RGB, depth 3) images, height 1 (1D gray strip),
//! variable height (0) and fixed-width (noise-padded) input shapes.
//! Tesseract equivalents: ImageData::PreScale, Input::PrepareLSTMInputs / PreparePixInput,
//! NetworkIO::FromPixes (Copy2DImage, Copy1DGreyImage, SetPixel, Randomize), Leptonica
//! pixScale (32 bpp: per-component 8 bpp path), pixConvertTo8 (RGB -> luminance), pixConvertTo32.
use crate::act::{TRand, round_f32};
use crate::forward::{Data, Tensor};
use crate::model::Model;
use crate::preprocess::{Gray, pix_scale};

/// input.cpp kMaxInputHeight (scaling limit for variable-height networks)
const MAX_INPUT_HEIGHT: usize = 48;

/// 24-bit RGB image (Leptonica 32 bpp, alpha ignored). `data` = [r, g, b] * w * h.
#[derive(Clone, Debug)]
pub struct Rgb {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Rgb {
    /// Extracts a single channel as a gray image (pixGetRGBComponent).
    fn channel(&self, c: usize) -> Gray {
        Gray {
            w: self.w,
            h: self.h,
            data: self.data.iter().skip(c).step_by(3).copied().collect(),
        }
    }
    /// pixCreateRGBImage
    fn from_channels(r: &Gray, g: &Gray, b: &Gray) -> Rgb {
        let mut data = Vec::with_capacity(r.data.len() * 3);
        for i in 0..r.data.len() {
            data.extend_from_slice(&[r.data[i], g.data[i], b.data[i]]);
        }
        Rgb {
            w: r.w,
            h: r.h,
            data,
        }
    }
}

/// Line image: 8 bpp gray or 32 bpp color (the two depths of Leptonica Pix that are used).
#[derive(Clone, Debug)]
pub enum Pix {
    Gray(Gray),
    Rgb(Rgb),
}

impl Pix {
    pub fn w(&self) -> usize {
        match self {
            Pix::Gray(g) => g.w,
            Pix::Rgb(c) => c.w,
        }
    }
    pub fn h(&self) -> usize {
        match self {
            Pix::Gray(g) => g.h,
            Pix::Rgb(c) => c.h,
        }
    }
    /// pixScale: at 32 bpp each component is scaled through the 8 bpp path (LI, 2x/4x LI, area mapping and
    /// unsharp masking use the same per-component arithmetic in Leptonica).
    pub fn scale(&self, sx: f32, sy: f32) -> Pix {
        match self {
            Pix::Gray(g) => Pix::Gray(pix_scale(g, sx, sy)),
            Pix::Rgb(c) => {
                let s = |i| pix_scale(&c.channel(i), sx, sy);
                Pix::Rgb(Rgb::from_channels(&s(0), &s(1), &s(2)))
            }
        }
    }
    /// pixInvert
    pub fn invert(&self) -> Pix {
        match self {
            Pix::Gray(g) => Pix::Gray(g.invert()),
            Pix::Rgb(c) => Pix::Rgb(Rgb {
                w: c.w,
                h: c.h,
                data: c.data.iter().map(|v| 255 - v).collect(),
            }),
        }
    }
    /// pixConvertTo8 (32 bpp: pixConvertRGBToLuminance, weights 0.3/0.5/0.2)
    pub fn to_gray(&self) -> Gray {
        match self {
            Pix::Gray(g) => g.clone(),
            Pix::Rgb(c) => {
                const RW: f32 = 0.3;
                const GW: f32 = 0.5;
                const BW: f32 = 0.2;
                let data = c
                    .data
                    .chunks_exact(3)
                    .map(|p| {
                        let v = RW * p[0] as f32 + GW * p[1] as f32 + BW * p[2] as f32;
                        (v as f64 + 0.5) as i32 as u8
                    })
                    .collect();
                Gray {
                    w: c.w,
                    h: c.h,
                    data,
                }
            }
        }
    }
    /// pixConvertTo32 (8 bpp gray -> r=g=b)
    pub fn to_rgb(&self) -> Rgb {
        match self {
            Pix::Rgb(c) => c.clone(),
            Pix::Gray(g) => Rgb {
                w: g.w,
                h: g.h,
                data: g.data.iter().flat_map(|&v| [v, v, v]).collect(),
            },
        }
    }
}

/// ImageData::PreScale: scales to the target height (min(h, 48) if 0); returns the scale factor.
pub fn pre_scale(pix: &Pix, target_height: usize) -> (Pix, f32) {
    let th = if target_height == 0 {
        pix.h().min(MAX_INPUT_HEIGHT)
    } else {
        target_height
    };
    let f = th as f32 / pix.h() as f32;
    (pix.scale(f, f), f)
}

/// STATS(0,255)::ile
fn ile(buckets: &[i32; 256], total: i32, frac: f64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let target = (frac * total as f64).clamp(1.0, total as f64);
    let mut sum = 0i32;
    let mut index = 0usize;
    while index <= 255 && (sum as f64) < target {
        sum += buckets[index];
        index += 1;
    }
    if index > 0 {
        index as f64 - (sum as f64 - target) / buckets[index - 1] as f64
    } else {
        0.0
    }
}

/// networkio.cpp ComputeBlackWhite
fn compute_black_white(p: &Gray) -> (f32, f32) {
    let (mut mins, mut maxes) = ([0i32; 256], [0i32; 256]);
    let (mut nmin, mut nmax) = (0, 0);
    if p.w >= 3 {
        let y = p.h / 2;
        let mut prev = p.at(0, y) as i32;
        let mut curr = p.at(1, y) as i32;
        for x in 1..p.w - 1 {
            let next = p.at(x + 1, y) as i32;
            if (curr < prev && curr <= next) || (curr <= prev && curr < next) {
                mins[curr as usize] += 1;
                nmin += 1;
            }
            if (curr > prev && curr >= next) || (curr >= prev && curr > next) {
                maxes[curr as usize] += 1;
                nmax += 1;
            }
            prev = curr;
            curr = next;
        }
    }
    if nmin == 0 {
        mins[0] += 1;
        nmin = 1;
    }
    if nmax == 0 {
        maxes[255] += 1;
        nmax = 1;
    }
    (
        ile(&mins, nmin, 0.25) as f32,
        ile(&maxes, nmax, 0.75) as f32,
    )
}

/// NetworkIO::SetPixel
#[inline]
fn set_pixel(d: &mut Data, i: usize, pixel: u8, black: f32, contrast: f32) {
    let fp = (pixel as i32 as f32 - black) / contrast - 1.0f32;
    match d {
        Data::I(v) => v[i] = round_f32(128.0f32 * fp).clamp(-127, 127) as i8,
        Data::F(v) => v[i] = fp,
    }
}

/// NetworkIO::Randomize
fn randomize(d: &mut Data, off: usize, n: usize, rng: &mut TRand) {
    match d {
        Data::I(v) => {
            (0..n).for_each(|i| v[off + i] = crate::act::round_f64(rng.signed_rand(127.0)) as i8)
        }
        Data::F(v) => (0..n).for_each(|i| v[off + i] = rng.signed_rand(1.0) as f32),
    }
}

/// NetworkIO::FromPix. `shape` = (height, width, depth) Network::InputShape;
/// if width is not 0, the image is cropped to that width or padded with RNG noise.
/// The image must already have the right depth/height via `prepare_pix_input`.
pub fn from_pix(
    pix: &Pix,
    shape: (usize, usize, usize),
    int_mode: bool,
    rng: &mut TRand,
) -> Result<Tensor, String> {
    let (sh, sw, depth) = shape;
    let width = if sw != 0 { sw } else { pix.w() };
    let height = if sh != 0 { sh } else { pix.h() };
    let (black, white) = match pix {
        Pix::Gray(g) if depth != 3 => compute_black_white(g),
        _ => (0.0f32, 255.0f32),
    };
    let mut contrast = (white - black) / 2.0f32;
    if contrast <= 0.0 {
        contrast = 1.0;
    }
    let new = |n: usize| {
        if int_mode {
            Data::I(vec![0; n])
        } else {
            Data::F(vec![0.0; n])
        }
    };
    if sh == 1 {
        // Copy1DGreyImage: depth = image height, output height 1
        let g = match pix {
            Pix::Gray(g) => g,
            Pix::Rgb(_) => return Err("1D input expects a grayscale image".into()),
        };
        if g.h != depth {
            return Err(format!("1D input: image height {} != depth {depth}", g.h));
        }
        let mut d = new(width * depth);
        let w = g.w.min(width);
        for x in 0..w {
            for y in 0..g.h {
                set_pixel(&mut d, x * depth + y, g.at(x, y), black, contrast);
            }
        }
        for x in w..width {
            randomize(&mut d, x * depth, depth, rng);
        }
        return Ok(Tensor {
            h: 1,
            w: width,
            c: depth,
            d,
        });
    }
    // Copy2DImage
    let color = depth == 3;
    let nf = depth;
    if !color && nf != 1 {
        return Err(format!("2D gray input depth {nf} not supported"));
    }
    let mut d = new(height * width * nf);
    let w = pix.w().min(width);
    let mut t = 0;
    for y in 0..height {
        let mut x = 0;
        if y < pix.h() {
            while x < w {
                match (pix, color) {
                    (Pix::Rgb(c), true) => {
                        for f in 0..3 {
                            set_pixel(
                                &mut d,
                                t * 3 + f,
                                c.data[(y * c.w + x) * 3 + f],
                                black,
                                contrast,
                            );
                        }
                    }
                    (Pix::Gray(g), false) => set_pixel(&mut d, t, g.at(x, y), black, contrast),
                    _ => return Err("image depth inconsistent with input shape".into()),
                }
                x += 1;
                t += 1;
            }
        }
        while x < width {
            randomize(&mut d, t * nf, nf, rng);
            x += 1;
            t += 1;
        }
    }
    Ok(Tensor {
        h: height,
        w: width,
        c: nf,
        d,
    })
}

/// Input::PreparePixInput: converts to 32 bpp if depth is 3, otherwise to 8 bpp; scales to the target
/// height (to the depth if height is 1, without scaling if 0) and applies FromPix.
pub fn prepare_pix_input(
    pix: &Pix,
    shape: (usize, usize, usize),
    int_mode: bool,
    rng: &mut TRand,
) -> Result<Tensor, String> {
    let converted;
    let input = match (pix, shape.2 == 3) {
        (Pix::Rgb(_), true) | (Pix::Gray(_), false) => pix,
        (_, color) => {
            converted = if color {
                Pix::Rgb(pix.to_rgb())
            } else {
                Pix::Gray(pix.to_gray())
            };
            &converted
        }
    };
    let target = if shape.0 == 1 { shape.2 } else { shape.0 };
    if target != 0 && target != input.h() {
        let f = target as f32 / input.h() as f32;
        return from_pix(&input.scale(f, f), shape, int_mode, rng);
    }
    from_pix(input, shape, int_mode, rng)
}

/// The input part of LSTMRecognizer::RecognizeLine: PrepareLSTMInputs (PreScale + minimum size
/// check) + PreparePixInput. Returns: (network input, PreScale factor, scaled image —
/// the inverted-color retry is done with `prepare_pix_input(&scaled.invert(), ..)`).
/// RNG: the caller must first do `Ctx::reset` (SetRandomSeed) and continue with the same RNG
/// without resetting forward (padding noise advances the RNG in fixed-width input).
pub fn prepare_line(
    pix: &Pix,
    model: &Model,
    rng: &mut TRand,
) -> Result<(Tensor, f32, Pix), String> {
    if pix.w() == 0 || pix.h() == 0 {
        return Err("empty image".into());
    }
    // pixScaleSmooth (scale < 0.02) not supported: error instead of panic
    let th = model.input_height();
    let th = if th == 0 {
        pix.h().min(MAX_INPUT_HEIGHT)
    } else {
        th
    };
    if (th as f32 / pix.h() as f32) < 0.02
        || (model.input_shape().0 == 1 && th != model.input_shape().2)
    {
        return Err("unsupported scale".into());
    }
    let (scaled, f) = pre_scale(pix, model.input_height());
    let min_width = model.x_scale_factor();
    if scaled.w() < min_width || scaled.h() < min_width {
        return Err(format!(
            "image too small for scaling ({}x{}, minimum {min_width})",
            scaled.w(),
            scaled.h()
        ));
    }
    let t = prepare_pix_input(&scaled, model.input_shape(), model.int_mode, rng)?;
    Ok((t, f, scaled))
}
