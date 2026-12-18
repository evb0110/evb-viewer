// Modified by EVB Viewer for in-memory page inference. See ../README.md.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/api/baseapi.cpp, src/ccmain/thresholder.cpp,
// src/ccmain/linerec.cpp
//   (C) Copyright 2006, Google Inc.
//   (C) Copyright 2008, Google Inc.
//   (C) Copyright 2013, Google Inc.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/pngio.c, src/pixconv.c, src/blend.c
//   Copyright (C) 2001 Leptonica.  All rights reserved.
//   Copyright (C) 2017 Milner Technologies, Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, sections 1 and 2.

pub use crate::netinput::{Pix, Rgb};
use crate::preprocess::Gray;

/// Borrowed image view accepted by the engine; obtained from `&Gray`, `&Pix`, or packed pixel slices.
#[derive(Clone, Copy, Debug)]
pub enum ImageRef<'a> {
    Gray(&'a Gray),
    Pix(&'a Pix),
    GraySlice { w: usize, h: usize, data: &'a [u8] },
    RgbSlice { w: usize, h: usize, data: &'a [u8] },
}

impl<'a> ImageRef<'a> {
    pub fn from_gray_slice(w: usize, h: usize, data: &'a [u8]) -> Self {
        ImageRef::GraySlice { w, h, data }
    }
    pub fn from_rgb_slice(w: usize, h: usize, data: &'a [u8]) -> Self {
        ImageRef::RgbSlice { w, h, data }
    }
}

impl<'a> From<&'a Gray> for ImageRef<'a> {
    fn from(g: &'a Gray) -> Self {
        ImageRef::Gray(g)
    }
}
impl<'a> From<&'a Pix> for ImageRef<'a> {
    fn from(p: &'a Pix) -> Self {
        match p {
            Pix::Gray(g) => ImageRef::Gray(g),
            _ => ImageRef::Pix(p),
        }
    }
}

impl ImageRef<'_> {
    pub fn width(&self) -> usize {
        match self {
            ImageRef::Gray(g) => g.w,
            ImageRef::Pix(p) => p.w(),
            ImageRef::GraySlice { w, .. } | ImageRef::RgbSlice { w, .. } => *w,
        }
    }
    pub fn height(&self) -> usize {
        match self {
            ImageRef::Gray(g) => g.h,
            ImageRef::Pix(p) => p.h(),
            ImageRef::GraySlice { h, .. } | ImageRef::RgbSlice { h, .. } => *h,
        }
    }
    pub(crate) fn as_gray_parts(&self) -> Option<(usize, usize, &[u8])> {
        match *self {
            ImageRef::Gray(g) | ImageRef::Pix(Pix::Gray(g)) => Some((g.w, g.h, &g.data)),
            ImageRef::GraySlice { w, h, data } => Some((w, h, data)),
            ImageRef::Pix(Pix::Rgb(_)) | ImageRef::RgbSlice { .. } => None,
        }
    }
    pub(crate) fn as_parts(&self) -> (usize, usize, usize, &[u8]) {
        match *self {
            ImageRef::Gray(g) | ImageRef::Pix(Pix::Gray(g)) => (g.w, g.h, 1, &g.data),
            ImageRef::GraySlice { w, h, data } => (w, h, 1, data),
            ImageRef::Pix(Pix::Rgb(c)) => (c.w, c.h, 3, &c.data),
            ImageRef::RgbSlice { w, h, data } => (w, h, 3, data),
        }
    }
    pub(crate) fn to_gray_owned(self) -> Gray {
        match self {
            ImageRef::Gray(g) | ImageRef::Pix(Pix::Gray(g)) => g.clone(),
            ImageRef::GraySlice { w, h, data } => Gray {
                w,
                h,
                data: data.to_vec(),
            },
            ImageRef::Pix(p) => p.to_gray(),
            ImageRef::RgbSlice { w, h, data } => {
                const RW: f32 = 0.3;
                const GW: f32 = 0.5;
                const BW: f32 = 0.2;
                let out = data
                    .chunks_exact(3)
                    .map(|p| {
                        let v = RW * p[0] as f32 + GW * p[1] as f32 + BW * p[2] as f32;
                        (v as f64 + 0.5) as i32 as u8
                    })
                    .collect();
                Gray { w, h, data: out }
            }
        }
    }
    /// Channel planes: 1 for gray, 3 for colour (R, G, B) — Tesseract's Otsu runs per channel.
    pub(crate) fn planes(&self) -> Vec<std::borrow::Cow<'_, Gray>> {
        use std::borrow::Cow;
        match *self {
            ImageRef::Gray(g) | ImageRef::Pix(Pix::Gray(g)) => vec![Cow::Borrowed(g)],
            ImageRef::GraySlice { w, h, data } => vec![Cow::Owned(Gray {
                w,
                h,
                data: data.to_vec(),
            })],
            ImageRef::Pix(Pix::Rgb(c)) => (0..3)
                .map(|k| {
                    Cow::Owned(Gray {
                        w: c.w,
                        h: c.h,
                        data: c.data.iter().skip(k).step_by(3).copied().collect(),
                    })
                })
                .collect(),
            ImageRef::RgbSlice { w, h, data } => (0..3)
                .map(|k| {
                    Cow::Owned(Gray {
                        w,
                        h,
                        data: data.iter().skip(k).step_by(3).copied().collect(),
                    })
                })
                .collect(),
        }
    }
    /// Copies the (x, y, w, h) region as an owned `Pix` (`pixClipRectangle`).
    pub(crate) fn crop_pix(&self, x0: usize, y0: usize, w: usize, h: usize) -> Pix {
        match *self {
            ImageRef::Gray(g) | ImageRef::Pix(Pix::Gray(g)) => Pix::Gray(g.crop(x0, y0, w, h)),
            ImageRef::GraySlice {
                w: sw, data: sdata, ..
            } => {
                let mut data = Vec::with_capacity(w * h);
                for y in y0..y0 + h {
                    data.extend_from_slice(&sdata[y * sw + x0..y * sw + x0 + w]);
                }
                Pix::Gray(Gray { w, h, data })
            }
            ImageRef::Pix(Pix::Rgb(c)) => {
                let mut data = Vec::with_capacity(w * h * 3);
                for y in y0..y0 + h {
                    data.extend_from_slice(&c.data[(y * c.w + x0) * 3..(y * c.w + x0 + w) * 3]);
                }
                Pix::Rgb(Rgb { w, h, data })
            }
            ImageRef::RgbSlice {
                w: sw, data: sdata, ..
            } => {
                let mut data = Vec::with_capacity(w * h * 3);
                for y in y0..y0 + h {
                    data.extend_from_slice(&sdata[(y * sw + x0) * 3..(y * sw + x0 + w) * 3]);
                }
                Pix::Rgb(Rgb { w, h, data })
            }
        }
    }
}

// ------------------------------------------------------------------ Leptonica arithmetic
