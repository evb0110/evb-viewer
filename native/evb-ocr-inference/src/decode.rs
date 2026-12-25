// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/unicharcompress.cpp
//   (C) Copyright 2015, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Simple greedy (best-path) CTC decoder + UnicharCompress code decoding.
//! NOTE: not Tesseract RecodeBeamSearch (beam + dawg dictionary); for PoC comparison.
