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

/// Borrowed image view accepted by the engine; obtained from `&Gray` and `&Pix` via `into()`.
#[derive(Clone, Copy, Debug)]
pub enum ImageRef<'a> {
    Gray(&'a Gray),
    Pix(&'a Pix),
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
        }
    }
    pub fn height(&self) -> usize {
        match self {
            ImageRef::Gray(g) => g.h,
            ImageRef::Pix(p) => p.h(),
        }
    }
    /// Channel planes: 1 for gray, 3 for colour (R, G, B) — Tesseract's Otsu runs per channel.
    pub(crate) fn planes(&self) -> Vec<std::borrow::Cow<'_, Gray>> {
        use std::borrow::Cow;
        match self {
            ImageRef::Gray(g) => vec![Cow::Borrowed(*g)],
            ImageRef::Pix(Pix::Gray(g)) => vec![Cow::Borrowed(g)],
            ImageRef::Pix(Pix::Rgb(c)) => (0..3)
                .map(|k| {
                    Cow::Owned(Gray {
                        w: c.w,
                        h: c.h,
                        data: c.data.iter().skip(k).step_by(3).copied().collect(),
                    })
                })
                .collect(),
        }
    }
    /// Copies the (x, y, w, h) region as an owned `Pix` (`pixClipRectangle`).
    pub(crate) fn crop_pix(&self, x0: usize, y0: usize, w: usize, h: usize) -> Pix {
        match *self {
            ImageRef::Gray(g) | ImageRef::Pix(Pix::Gray(g)) => Pix::Gray(g.crop(x0, y0, w, h)),
            ImageRef::Pix(Pix::Rgb(c)) => {
                let mut data = Vec::with_capacity(w * h * 3);
                for y in y0..y0 + h {
                    data.extend_from_slice(&c.data[(y * c.w + x0) * 3..(y * c.w + x0 + w) * 3]);
                }
                Pix::Rgb(Rgb { w, h, data })
            }
        }
    }
}

// ------------------------------------------------------------------ Leptonica arithmetic
