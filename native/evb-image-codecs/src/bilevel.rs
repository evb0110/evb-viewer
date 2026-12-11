//! Lossless encoders for one-bit bitmaps in the canonical polarity shared by
//! JBIG2 and the CCITT decoder: MSB-first rows of `ceil(width / 8)` bytes in
//! which a set bit marks a black pixel and padding bits are zero.
//!
//! Each encoder decodes its own output again and fails unless every pixel
//! comes back unchanged, so a caller never stores a lossy re-encoding.

use fax::{encoder::Encoder as FaxEncoder, Color, VecWriter};

use crate::Result;

fn validate_rows(rows: &[u8], width: u32, height: u32) -> Result<usize> {
    let stride = (width as usize).div_ceil(8);
    let expected = stride
        .checked_mul(height as usize)
        .ok_or("Bilevel rows do not match their dimensions")?;
    if width == 0 || height == 0 || rows.len() != expected {
        return Err("Bilevel rows do not match their dimensions".into());
    }
    Ok(stride)
}

struct PackedRowColors<'a> {
    bytes: &'a [u8],
    byte_index: usize,
    current: u8,
    bits_in_current: u8,
    remaining: usize,
}

impl<'a> PackedRowColors<'a> {
    #[inline]
    fn new(row: &'a [u8], width: usize) -> Self {
        Self {
            bytes: row,
            byte_index: 0,
            current: 0,
            bits_in_current: 0,
            remaining: width,
        }
    }
}

impl Iterator for PackedRowColors<'_> {
    type Item = Color;

    #[inline]
    fn next(&mut self) -> Option<Color> {
        if self.remaining == 0 {
            return None;
        }
        if self.bits_in_current == 0 {
            self.current = self.bytes[self.byte_index];
            self.byte_index += 1;
            self.bits_in_current = 8;
        }
        let color = if self.current & 0x80 != 0 {
            Color::Black
        } else {
            Color::White
        };
        self.current <<= 1;
        self.bits_in_current -= 1;
        self.remaining -= 1;
        Some(color)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

/// A Group 4 (`/K -1`) stream of `rows`, with black coded as black, so a PDF
/// reads it with `/BlackIs1 false` and the default `/Decode [0 1]`.
pub fn encode_ccitt_g4(rows: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let stride = validate_rows(rows, width, height)?;
    let line_width = u16::try_from(width).map_err(|_| "Bilevel width exceeds CCITT limits")?;
    let mut encoder = FaxEncoder::new(VecWriter::with_capacity((rows.len() / 4).max(4096)));
    for row in rows.chunks_exact(stride) {
        encoder
            .encode_line(
                PackedRowColors::new(row, width as usize),
                u32::from(line_width),
            )
            .map_err(|_| "Failed to encode a CCITT Group 4 line")?;
    }
    let data = encoder
        .finish()
        .map_err(|_| "Failed to finish a CCITT Group 4 stream")?
        .finish();
    let mut decoded = vec![0u8; rows.len()];
    crate::ccitt::decode_g4_rows(
        data.iter().map(|&byte| Ok(byte)),
        width,
        stride,
        &mut decoded,
    )?;
    if decoded != rows {
        return Err("CCITT Group 4 encoding did not reproduce its bitmap".into());
    }
    Ok(data)
}

/// A PDF-embedded JBIG2 generic region (no globals) of `rows`, whose set bits
/// a PDF reads as black under the default `/Decode [0 1]`.
pub fn encode_jbig2_generic(rows: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    validate_rows(rows, width, height)?;
    jbig2_codec::encode_pdf_generic_verified(jbig2_codec::Bilevel {
        width,
        height,
        rows,
    })
    .map_err(|error| format!("JBIG2 encoding failed: {error}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkerboard(width: u32, height: u32) -> Vec<u8> {
        let stride = (width as usize).div_ceil(8);
        let mut rows = vec![0u8; stride * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                if (x / 3 + y / 2) % 2 == 0 {
                    rows[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        rows
    }

    #[test]
    fn both_encoders_round_trip_a_non_byte_aligned_bitmap() {
        let rows = checkerboard(13, 9);
        assert!(!encode_ccitt_g4(&rows, 13, 9).unwrap().is_empty());
        assert!(!encode_jbig2_generic(&rows, 13, 9).unwrap().is_empty());
    }

    #[test]
    fn rejects_rows_that_do_not_match_their_size() {
        assert!(encode_ccitt_g4(&[0u8; 3], 13, 2).is_err());
        assert!(encode_jbig2_generic(&[0u8; 3], 13, 2).is_err());
    }
}
