// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/classify/intfx.cpp
//   (c) Copyright Hewlett-Packard Company, 1988.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Subset of intfx.cpp: `Classify::ExtractFeatures` / `BlobToTrainingSample` character
//! normalized (cn) features, polygon path (`src_outline == nullptr`,
//! `poly_allow_detailed_fx = false`; `classify_nonlinear_norm = false`). Baseline (bl)
//! features are only for the adaptive classifier, not used in OSD.
use super::poly::TBlob;
use crate::page::geom::{FCoord, int_cast_rounded, int_cast_rounded_f};

/// intfx.h kStandardFeatureLength
pub const STANDARD_FEATURE_LENGTH: f64 = 64.0 / 5.0;

/// INT_FEATURE_STRUCT (X, Y, Theta)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntFeature {
    pub x: u8,
    pub y: u8,
    pub theta: u8,
}

impl IntFeature {
    /// `INT_FEATURE_STRUCT(const FCOORD &pos, uint8_t theta)`
    fn from_pos(pos: FCoord, theta: u8) -> IntFeature {
        let c = |v: f32| -> u8 {
            let i = ((v as f64 + 0.5) as i32) as i16; // static_cast<int16_t>(double)
            i.clamp(0, 255) as u8
        };
        IntFeature {
            x: c(pos.x),
            y: c(pos.y),
            theta,
        }
    }
}

/// INT_FX_RESULT_STRUCT (fields used)
#[derive(Clone, Copy, Debug, Default)]
pub struct FxInfo {
    pub length: i32,
    pub rx: i32,
    pub ry: i32,
    pub xmean: i32,
    pub ymean: i32,
}

/// cn DENORM (`SetupNormalization(nullptr, nullptr, &blob.denorm(), cx, cy, 51.2/mx, 51.2/my,
/// 128, 128)`) `LocalNormTransform` (FCOORD).
struct CnDenorm {
    x_origin: f32,
    y_origin: f32,
    x_scale: f32,
    y_scale: f32,
}

impl CnDenorm {
    fn local_norm(&self, x: f32, y: f32) -> FCoord {
        let tx = (x - self.x_origin) * self.x_scale;
        let ty = (y - self.y_origin) * self.y_scale;
        FCoord::new(tx + 128.0, ty + 128.0)
    }
}

/// `ComputeFeatures(start_pt, end_pt, feature_length, features)`
fn compute_features(start: FCoord, end: FCoord, feature_length: f64, out: &mut Vec<IntFeature>) {
    let fv = end - start;
    if fv.x == 0.0 && fv.y == 0.0 {
        return;
    }
    let theta = fv.to_direction();
    let target_length = fv.length() as f64;
    let num_features = int_cast_rounded(target_length / feature_length);
    if num_features == 0 {
        return;
    }
    let lambda_step = 1.0 / num_features as f64;
    let mut lambda = lambda_step / 2.0;
    for _ in 0..num_features {
        // feature_pt += feature_vector * lambda (FCOORD * float; separate multiply and add)
        let l = lambda as f32;
        let p = FCoord::new(start.x + fv.x * l, start.y + fv.y * l);
        out.push(IntFeature::from_pos(p, theta));
        lambda += lambda_step;
    }
}

/// `BlobToTrainingSample(blob, false, &fx_info, &bl_features)`: cn features and fx_info.
/// The blob must be normalized with `TBLOB::Normalize`.
pub fn extract_cn_features(blob: &TBlob) -> (Vec<IntFeature>, FxInfo) {
    let (center, sm, length) = blob.compute_moments();
    let fx = FxInfo {
        length,
        rx: int_cast_rounded_f(sm.y),
        ry: int_cast_rounded_f(sm.x),
        xmean: int_cast_rounded_f(center.x),
        ymean: int_cast_rounded_f(center.y),
    };
    let dn = CnDenorm {
        x_origin: center.x,
        y_origin: center.y,
        x_scale: 51.2f32 / sm.x,
        y_scale: 51.2f32 / sm.y,
    };
    let mut feats = Vec::new();
    for o in &blob.outlines {
        let n = o.pts.len();
        for k in 0..n {
            let (x0, y0) = o.pts[k];
            let (x1, y1) = o.pts[(k + 1) % n];
            let s = dn.local_norm(x0 as f32, y0 as f32);
            let e = dn.local_norm(x1 as f32, y1 as f32);
            compute_features(s, e, STANDARD_FEATURE_LENGTH, &mut feats);
        }
    }
    (feats, fx)
}
