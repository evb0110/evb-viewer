// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccutil/serialis.cpp
//   (C) Copyright 1990, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

/// Identical to Tesseract TFile: little-endian, length-prefixed string/vector.
pub struct Reader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

macro_rules! rd {
    ($name:ident, $t:ty) => {
        pub fn $name(&mut self) -> Result<$t, String> {
            const N: usize = std::mem::size_of::<$t>();
            let b = self.take(N)?;
            Ok(<$t>::from_le_bytes(b.try_into().unwrap()))
        }
    };
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.buf.len() {
            return Err(format!("EOF at {} (+{})", self.pos, n));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    rd!(i8, i8);
    rd!(u8, u8);
    rd!(i32, i32);
    rd!(u32, u32);
    rd!(i64, i64);
    rd!(f32, f32);
    rd!(f64, f64);
    pub fn string(&mut self) -> Result<String, String> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}
