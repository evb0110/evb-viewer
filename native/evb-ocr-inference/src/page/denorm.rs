// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/normalis.cpp
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! The subset of normalis.cpp DENORM used in page layout: a layer chain containing rotation and scale
//! (ColumnFinder `denorm_`: the `rotation_` layer, the RTL mirror layer (x scale -1),
//! the deskew layer). Origin 0, final shift 0; no block; no x/y map.
#![allow(dead_code)]

use super::geom::{FCoord, ICoord};

/// A single DENORM layer
#[derive(Clone, Copy, Debug)]
pub struct DenormLayer {
    /// `rotation_` (None = nullptr)
    pub rotation: Option<FCoord>,
    pub x_scale: f32,
    pub y_scale: f32,
}

/// DENORM layer chain (`predecessor_` order: the first element is the first normalization)
#[derive(Clone, Debug, Default)]
pub struct Denorm {
    pub layers: Vec<DenormLayer>,
}

impl Denorm {
    /// Single layer: `SetupNormalization(nullptr, &rotation, nullptr, 0, 0, 1, 1, 0, 0)`
    pub fn new(rotation: Option<FCoord>) -> Denorm {
        Denorm {
            layers: vec![DenormLayer {
                rotation,
                x_scale: 1.0,
                y_scale: 1.0,
            }],
        }
    }
    /// New layer (its predecessor is `self`)
    pub fn push(&mut self, rotation: Option<FCoord>, x_scale: f32, y_scale: f32) {
        self.layers.push(DenormLayer {
            rotation,
            x_scale,
            y_scale,
        });
    }

    /// `LocalDenormTransform(FCOORD)`: layer `i`
    fn local_denorm(&self, i: usize, pt: FCoord) -> FCoord {
        let l = &self.layers[i];
        let mut rotated = FCoord::new(pt.x - 0.0, pt.y - 0.0);
        if let Some(r) = l.rotation {
            let inv = FCoord::new(r.x, -r.y);
            rotated.rotate(inv);
        }
        FCoord::new(rotated.x / l.x_scale + 0.0, rotated.y / l.y_scale + 0.0)
    }
    /// `DenormTransform(nullptr, FCOORD)`: the whole chain (from the last layer to the first)
    pub fn denorm_transform_f(&self, pt: FCoord) -> FCoord {
        let mut p = pt;
        for i in (0..self.layers.len()).rev() {
            p = self.local_denorm(i, p);
        }
        p
    }
    /// `DenormTransform(nullptr, TPOINT)`: with IntCastRounded
    pub fn denorm_transform(&self, pt: ICoord) -> ICoord {
        let f = self.denorm_transform_f(FCoord::new(pt.x as f32, pt.y as f32));
        ICoord::new(
            super::geom::int_cast_rounded_f(f.x),
            super::geom::int_cast_rounded_f(f.y),
        )
    }
    /// `LocalNormTransform(FCOORD)`: layer `i`
    fn local_norm(&self, i: usize, pt: FCoord) -> FCoord {
        let l = &self.layers[i];
        let mut t = FCoord::new(pt.x - 0.0, pt.y - 0.0);
        t.x *= l.x_scale;
        t.y *= l.y_scale;
        if let Some(r) = l.rotation {
            t.rotate(r);
        }
        FCoord::new(t.x + 0.0, t.y + 0.0)
    }
    /// `NormTransform(nullptr, FCOORD)`: from the first layer to the last
    pub fn norm_transform_f(&self, pt: FCoord) -> FCoord {
        let mut p = pt;
        for i in 0..self.layers.len() {
            p = self.local_norm(i, p);
        }
        p
    }
}
