//! Small INT8 network that tells Arabic-Indic digits from letters.
//!
//! It sees one connected shape at a time, in a square window of 2.8 digit
//! heights: the page ink, and the shape alone. Trained on drawn pages with
//! freely licensed fonts and on public-domain scans.

use crate::{conv2d_3x3_s1_relu, conv2d_3x3_s2_relu, linear, ConvParams, EvbNetArchive};
use scan_primitives::parallel::prelude::*;
use std::sync::OnceLock;

const MODEL_BYTES: &[u8] = include_bytes!("../models/arabic_digits_v1.evbnet");

/// Side of the input window.
pub const WINDOW: usize = 32;
/// Values per input: page ink, then the shape alone.
pub const INPUT: usize = 2 * WINDOW * WINDOW;
/// Something else, the digits 0 to 9, a slash, a bracket.
pub const CLASSES: usize = 13;

pub struct ArabicDigits {
    convs: [ConvParams; 5],
    out: ConvParams,
}

impl ArabicDigits {
    pub fn global() -> &'static Self {
        static MODEL: OnceLock<ArabicDigits> = OnceLock::new();
        MODEL.get_or_init(|| {
            let mut archive = EvbNetArchive::from_bytes(MODEL_BYTES);
            Self {
                convs: ["conv1", "conv2", "conv3", "conv4", "conv5"]
                    .map(|name| archive.take_conv(name)),
                out: archive.take_conv("fc"),
            }
        })
    }

    /// Classes of many windows. `window` makes the input with the given index.
    pub fn classify_all(
        &self,
        count: usize,
        window: impl Fn(usize) -> [f32; INPUT] + Sync,
    ) -> Vec<[f32; CLASSES]> {
        (0..count)
            .into_par_iter()
            .map(|i| self.classify(&window(i)))
            .collect()
    }

    /// Probability of each class for one window of values from 0 to 1.
    pub fn classify(&self, window: &[f32; INPUT]) -> [f32; CLASSES] {
        let [c1, c2, c3, c4, c5] = &self.convs;
        let x = conv2d_3x3_s1_relu(window, WINDOW, WINDOW, c1);
        let x = conv2d_3x3_s2_relu(&x, c1.c_out, 32, 32, c2);
        let x = conv2d_3x3_s2_relu(&x, c2.c_out, 16, 16, c3);
        let x = conv2d_3x3_s2_relu(&x, c3.c_out, 8, 8, c4);
        let x = conv2d_3x3_s1_relu(&x, 4, 4, c5);
        let logits = linear(&x, &self.out, false);
        let top = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let mut p = [0.; CLASSES];
        for (p, l) in p.iter_mut().zip(&logits) {
            *p = (l - top).exp();
        }
        let sum: f32 = p.iter().sum();
        p.map(|v| v / sum)
    }
}
