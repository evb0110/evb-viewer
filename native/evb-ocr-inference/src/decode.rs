// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/unicharcompress.cpp
//   (C) Copyright 2015, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Simple greedy (best-path) CTC decoder + UnicharCompress code decoding.
//! NOTE: not Tesseract RecodeBeamSearch (beam + dawg dictionary); for PoC comparison.
use crate::model::Model;
use std::collections::HashMap;

pub struct Decoder {
    map: HashMap<Vec<i32>, usize>,
    max_len: usize,
    null: usize,
}

impl Decoder {
    pub fn new(m: &Model) -> Self {
        let mut map = HashMap::new();
        let mut max_len = 1;
        for (id, code) in m.encoder.iter().enumerate() {
            if !code.is_empty() {
                map.insert(code.clone(), id); // C++ decoder_[code]=c: last writer wins
                max_len = max_len.max(code.len());
            }
        }
        Decoder {
            map,
            max_len,
            null: m.null_char as usize,
        }
    }

    pub fn greedy(&self, m: &Model, probs: &[f32], nclass: usize) -> String {
        let mut out = String::new();
        let mut prev = usize::MAX;
        let mut cur: Vec<i32> = vec![];
        for row in probs.chunks(nclass) {
            let (mut best, mut bv) = (0, f32::MIN);
            for (i, &v) in row.iter().enumerate() {
                if v > bv {
                    bv = v;
                    best = i;
                }
            }
            if best != prev && best != self.null {
                cur.push(best as i32);
                if let Some(&id) = self.map.get(&cur) {
                    out.push_str(&m.unicharset.s[id]);
                    cur.clear();
                } else if cur.len() >= self.max_len {
                    cur.clear();
                }
            }
            prev = best;
        }
        out
    }
}
