//! Compact folded-BN INT8 `OrientationNet` runner (4-way `0 / 90 / 180 / 270` degrees).
//!
//! Uses a square center crop resized to `256x256` RGB so aspect ratio never leaks
//! orientation, plus a readable-text confidence head for abstention on blank pages
//! and full-page plates/maps.

use crate::{
    conv2d_3x3_s2_relu, ds_seq, linear, maxpool2d_2x2, resize_rgb_3ch, sigmoid, ConvParams,
    DsBlockParams, EvbNetArchive,
};
use serde::{Deserialize, Serialize};

pub const ORIENTATION_IN_SZ: usize = 256;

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

    /// Forward pass on `[3, 256, 256]` CHW float32 input.
    pub fn forward(&self, input: &[f32]) -> OrientationPrediction {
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

    pub fn predict_page(
        &self,
        src_w: usize,
        src_h: usize,
        mut sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
    ) -> OrientationPrediction {
        let side = src_w.min(src_h).max(1);
        let x0 = (src_w.saturating_sub(side)) / 2;
        let y0 = (src_h.saturating_sub(side)) / 2;
        let input = resize_rgb_3ch(side, side, ORIENTATION_IN_SZ, ORIENTATION_IN_SZ, |x, y| {
            sample_rgb(x0 + x, y0 + y)
        });
        self.forward(&input)
    }
}
