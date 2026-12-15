//! Compact folded-BN INT8 `OrientationNet` runner (4-way `0 / 90 / 180 / 270` degrees).
//!
//! Uses a 2-crop glyph-scale square ensemble (`0.45 * min(w, h)` resized to `256x256` RGB)
//! placed along the page's longer axis so aspect ratio never leaks orientation while
//! keeping ascenders, descenders, and square-script roof bars sharp, plus a readable-text
//! confidence head for abstention on blank pages and full-page plates/maps.

use crate::{
    conv2d_3x3_s2_relu, ds_seq, linear, maxpool2d_2x2, resize_gray_3ch, resize_rgb_3ch, sigmoid,
    ConvParams, DsBlockParams, EvbNetArchive,
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const ORIENTATION_MODEL_BYTES: &[u8] = include_bytes!("../models/orientation_v1.evbnet");
static GLOBAL_ORIENTATION_MODEL: OnceLock<OrientationModel> = OnceLock::new();

pub const ORIENTATION_IN_SZ: usize = 256;
/// Calibrated probability threshold yielding 0% false rotations across held-out upright books.
pub const ORIENTATION_CONFIDENCE_THRESHOLD: f32 = 0.95;
/// Minimum readable-text confidence required before rotating a page.
pub const ORIENTATION_HAS_TEXT_THRESHOLD: f32 = 0.65;

pub fn global_orientation_model() -> &'static OrientationModel {
    GLOBAL_ORIENTATION_MODEL.get_or_init(|| OrientationModel::from_bytes(ORIENTATION_MODEL_BYTES))
}

pub fn detect_page_orientation(
    src_w: usize,
    src_h: usize,
    sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
) -> OrientationPrediction {
    global_orientation_model().predict_page(src_w, src_h, sample_rgb)
}

pub fn detect_page_orientation_gray(
    src_w: usize,
    src_h: usize,
    sample_gray: impl FnMut(usize, usize) -> u8,
) -> OrientationPrediction {
    global_orientation_model().predict_page_gray(src_w, src_h, sample_gray)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrientationPrediction {
    /// Clockwise rotation needed to make the page upright: `0`, `90`, `180`, or `270`.
    /// Note: if the scanned image was rotated `90` deg CW, rotating it `270` deg CW
    /// restores it to upright. `detected_degrees` is the page's current clockwise rotation.
    pub detected_degrees: u16,
    /// Softmax probability of `detected_degrees` in `[0, 1]`.
    pub confidence: f32,
    /// Readable-text confidence in `[0, 1]` (abstains on blank/plate pages when low).
    pub has_text: f32,
    /// Full `[p0, p90, p180, p270]` softmax distribution.
    pub probabilities: [f32; 4],
}

pub struct OrientationModel {
    stem1: ConvParams,
    stem2: ConvParams,
    enc2: [DsBlockParams; 2],
    enc3: [DsBlockParams; 2],
    enc4: [DsBlockParams; 2],
    enc5: [DsBlockParams; 2],
    fc0: ConvParams,
    fc1: ConvParams,
}

impl OrientationModel {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut archive = EvbNetArchive::from_bytes(bytes);
        Self {
            stem1: archive.take_conv("stem1"),
            stem2: archive.take_conv("stem2"),
            enc2: [archive.take_ds("enc2.0"), archive.take_ds("enc2.1")],
            enc3: [archive.take_ds("enc3.0"), archive.take_ds("enc3.1")],
            enc4: [archive.take_ds("enc4.0"), archive.take_ds("enc4.1")],
            enc5: [archive.take_ds("enc5.0"), archive.take_ds("enc5.1")],
            fc0: archive.take_conv("fc.0"),
            fc1: archive.take_conv("fc.1"),
        }
    }

    /// Raw `[logit_0, logit_90, logit_180, logit_270, logit_has_text]` on `[3, 256, 256]` CHW input.
    pub fn forward_logits(&self, input: &[f32]) -> [f32; 5] {
        let s1 = conv2d_3x3_s2_relu(input, 3, ORIENTATION_IN_SZ, ORIENTATION_IN_SZ, &self.stem1); // 128
        let s2_in = conv2d_3x3_s2_relu(&s1, self.stem1.c_out, 128, 128, &self.stem2); // 64
        drop(s1);
        let s2 = ds_seq(&s2_in, 64, 64, &self.enc2);
        drop(s2_in);

        let p2 = maxpool2d_2x2(&s2, self.enc2[1].pw.c_out, 64, 64); // 32
        drop(s2);
        let s3 = ds_seq(&p2, 32, 32, &self.enc3);
        drop(p2);

        let p3 = maxpool2d_2x2(&s3, self.enc3[1].pw.c_out, 32, 32); // 16
        drop(s3);
        let s4 = ds_seq(&p3, 16, 16, &self.enc4);
        drop(p3);

        let p4 = maxpool2d_2x2(&s4, self.enc4[1].pw.c_out, 16, 16); // 8
        drop(s4);
        let s5 = ds_seq(&p4, 8, 8, &self.enc5);
        drop(p4);

        let c5 = self.enc5[1].pw.c_out;
        let plane = 64usize; // 8 * 8
        let mut feat = Vec::with_capacity(c5 * 2);
        for c in 0..c5 {
            let p = &s5[c * plane..(c + 1) * plane];
            let sum: f32 = p.iter().copied().sum();
            feat.push(sum * (1.0 / 64.0));
        }
        for c in 0..c5 {
            let p = &s5[c * plane..(c + 1) * plane];
            let mx = p.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            feat.push(mx);
        }
        let h0 = linear(&feat, &self.fc0, true);
        let logits = linear(&h0, &self.fc1, false);
        [logits[0], logits[1], logits[2], logits[3], logits[4]]
    }

    fn prediction_from_logits(logits: [f32; 5]) -> OrientationPrediction {
        let max_l = logits[0..4]
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        let mut exps = [0.0f32; 4];
        let mut sum = 0.0f32;
        for i in 0..4 {
            exps[i] = (logits[i] - max_l).exp();
            sum += exps[i];
        }
        let mut probs = [0.0f32; 4];
        let mut best_idx = 0usize;
        for i in 0..4 {
            probs[i] = exps[i] / sum;
            if probs[i] > probs[best_idx] {
                best_idx = i;
            }
        }
        let degrees = [0u16, 90, 180, 270][best_idx];
        OrientationPrediction {
            detected_degrees: degrees,
            confidence: probs[best_idx],
            has_text: sigmoid(logits[4]),
            probabilities: probs,
        }
    }

    /// Forward pass on `[3, 256, 256]` CHW float32 input.
    pub fn forward(&self, input: &[f32]) -> OrientationPrediction {
        Self::prediction_from_logits(self.forward_logits(input))
    }

    pub fn predict_page(
        &self,
        src_w: usize,
        src_h: usize,
        mut sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
    ) -> OrientationPrediction {
        self.predict_page_crops(src_w, src_h, |x0, y0, side| {
            resize_rgb_3ch(side, side, ORIENTATION_IN_SZ, ORIENTATION_IN_SZ, |x, y| {
                sample_rgb(x0 + x, y0 + y)
            })
        })
    }

    pub fn predict_page_gray(
        &self,
        src_w: usize,
        src_h: usize,
        mut sample_gray: impl FnMut(usize, usize) -> u8,
    ) -> OrientationPrediction {
        self.predict_page_crops(src_w, src_h, |x0, y0, side| {
            resize_gray_3ch(side, side, ORIENTATION_IN_SZ, ORIENTATION_IN_SZ, |x, y| {
                sample_gray(x0 + x, y0 + y)
            })
        })
    }

    fn predict_page_crops(
        &self,
        src_w: usize,
        src_h: usize,
        mut build_crop: impl FnMut(usize, usize, usize) -> Vec<f32>,
    ) -> OrientationPrediction {
        let min_dim = src_w.min(src_h).max(1);
        let side = ((min_dim as f32 * 0.45) as usize)
            .max(64)
            .min(min_dim)
            .max(1);
        let crops: [(usize, usize); 2] = if src_h >= src_w {
            let x0 = src_w.saturating_sub(side) / 2;
            let span = src_h.saturating_sub(side);
            let y_top = ((span as f32) * 0.30) as usize;
            let y_bot = ((span as f32) * 0.70) as usize;
            [(x0, y_top), (x0, y_bot)]
        } else {
            let y0 = src_h.saturating_sub(side) / 2;
            let span = src_w.saturating_sub(side);
            let x_left = ((span as f32) * 0.30) as usize;
            let x_right = ((span as f32) * 0.70) as usize;
            [(x_left, y0), (x_right, y0)]
        };

        let mut mean_logits = [0.0f32; 5];
        let mut active_crops = 0usize;
        let plane = ORIENTATION_IN_SZ * ORIENTATION_IN_SZ;
        for (x0, y0) in crops {
            let input = build_crop(x0, y0, side);
            // Skip CNN inference and abstain on blank / near-uniform crops that carry no text signal.
            let mut sum = 0.0f64;
            let mut sum_sq = 0.0f64;
            for idx in 0..plane {
                let y = 0.299 * (input[idx] as f64)
                    + 0.587 * (input[plane + idx] as f64)
                    + 0.114 * (input[2 * plane + idx] as f64);
                sum += y;
                sum_sq += y * y;
            }
            let n = plane as f64;
            let mean = sum / n;
            let variance = (sum_sq / n - mean * mean).max(0.0);
            if variance.sqrt() < 0.025 {
                continue;
            }
            let logits = self.forward_logits(&input);
            for (acc, v) in mean_logits.iter_mut().zip(logits) {
                *acc += v;
            }
            active_crops += 1;
        }
        if active_crops == 0 {
            return OrientationPrediction {
                detected_degrees: 0,
                confidence: 0.0,
                has_text: 0.0,
                probabilities: [1.0, 0.0, 0.0, 0.0],
            };
        }
        let inv = 1.0 / (active_crops as f32);
        for acc in &mut mean_logits {
            *acc *= inv;
        }
        Self::prediction_from_logits(mean_logits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_orientation_model_matches_pytorch_parity_ref() {
        let model = global_orientation_model();
        let plane = ORIENTATION_IN_SZ * ORIENTATION_IN_SZ;
        let mut inp = vec![0.90f32; 3 * plane];
        for row in (20..ORIENTATION_IN_SZ - 20).step_by(14) {
            for r in row..(row + 4).min(ORIENTATION_IN_SZ) {
                for c in 24..(ORIENTATION_IN_SZ - 24) {
                    let idx = r * ORIENTATION_IN_SZ + c;
                    inp[idx] = 0.2;
                    inp[plane + idx] = 0.2;
                    inp[2 * plane + idx] = 0.2;
                }
            }
        }
        let pred = model.forward(&inp);
        let expected_probs = [0.087377f32, 0.000973, 0.910588, 0.001062];
        for (got, want) in pred.probabilities.iter().zip(expected_probs) {
            assert!(
                (got - want).abs() < 0.03,
                "probability mismatch: got={got}, want={want}, full={:?}",
                pred.probabilities
            );
        }
        assert!(
            (pred.has_text - 0.537715).abs() < 0.04,
            "has_text mismatch: got={}, want=0.537715",
            pred.has_text
        );
        assert_eq!(pred.detected_degrees, 180);
    }

    #[test]
    fn predict_page_handles_blank_portrait_landscape_and_tiny_pages() {
        let blank_portrait = detect_page_orientation(800, 1200, |_, _| [245, 245, 245]);
        assert!(
            blank_portrait.has_text < ORIENTATION_HAS_TEXT_THRESHOLD,
            "blank page should abstain: has_text={}",
            blank_portrait.has_text
        );
        let blank_landscape = detect_page_orientation(1200, 800, |_, _| [245, 245, 245]);
        assert!(
            blank_landscape.has_text < ORIENTATION_HAS_TEXT_THRESHOLD,
            "blank landscape page should abstain: has_text={}",
            blank_landscape.has_text
        );
        let tiny = detect_page_orientation(32, 48, |_, _| [240, 240, 240]);
        assert!([0, 90, 180, 270].contains(&tiny.detected_degrees));
        let prob_sum: f32 = tiny.probabilities.iter().sum();
        assert!((prob_sum - 1.0).abs() < 1e-4);
    }
}
