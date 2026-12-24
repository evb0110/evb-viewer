//! Lossless encoders for one-bit bitmaps in the canonical polarity shared by
//! JBIG2 and the CCITT decoder: MSB-first rows of `ceil(width / 8)` bytes in
//! which a set bit marks a black pixel and padding bits are zero.
//!
//! Each encoder decodes its own output again and fails unless every pixel
//! comes back unchanged, so a caller never stores a lossy re-encoding.

use fax::maps::{black, white, EDFB_HALF};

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

struct FastBitWriter {
    data: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl FastBitWriter {
    #[inline]
    fn with_capacity(byte_capacity: usize) -> Self {
        Self {
            data: Vec::with_capacity(byte_capacity),
            acc: 0,
            bits: 0,
        }
    }

    #[inline(always)]
    fn write(&mut self, code: u16, len: u8) {
        let len = u32::from(len);
        self.acc = (self.acc << len) | u64::from(code);
        self.bits = self.bits.wrapping_add(len);
        if self.bits >= 32 {
            let shift = self.bits.wrapping_sub(32);
            let word = (self.acc >> shift) as u32;
            self.data.extend_from_slice(&word.to_be_bytes());
            self.bits = shift;
        }
    }

    #[inline]
    fn write_ones(&mut self, mut count: usize) {
        while count >= 32 {
            self.acc = (self.acc << 32) | u64::from(u32::MAX);
            self.bits = self.bits.wrapping_add(32);
            let shift = self.bits.wrapping_sub(32);
            let word = (self.acc >> shift) as u32;
            self.data.extend_from_slice(&word.to_be_bytes());
            self.bits = shift;
            count -= 32;
        }
        if count > 0 {
            let mask = (1u64 << count) - 1;
            self.acc = (self.acc << count) | mask;
            self.bits = self.bits.wrapping_add(count as u32);
            if self.bits >= 32 {
                let shift = self.bits.wrapping_sub(32);
                let word = (self.acc >> shift) as u32;
                self.data.extend_from_slice(&word.to_be_bytes());
                self.bits = shift;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        while self.bits >= 8 {
            self.bits -= 8;
            self.data.push((self.acc >> self.bits) as u8);
        }
        if self.bits > 0 {
            self.data.push((self.acc << (8 - self.bits)) as u8);
        }
        self.data
    }
}

/// Scans an MSB-first packed bilevel row 64 pixels at a time using hardware
/// `leading_zeros`, pushing every color-change column index (`0..width`) into
/// `out` starting from imaginary white before column 0.
fn collect_row_transitions(row: &[u8], width: usize, out: &mut Vec<i32>) {
    out.clear();
    let mut black = false;
    let mut bit_offset = 0u32;
    let full_words = (width / 64).min(row.len() / 8);

    for chunk in row[..full_words * 8].chunks_exact(8) {
        let word = u64::from_be_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        if (!black && word == 0) || (black && word == u64::MAX) {
            bit_offset = bit_offset.wrapping_add(64);
            continue;
        }
        let mut bit = 0u32;
        while bit < 64 {
            let remaining = 64 - bit;
            let shifted = word << bit;
            let probe = if black { !shifted } else { shifted };
            let run = probe.leading_zeros().min(remaining);
            bit = bit.wrapping_add(run);
            if bit < 64 {
                out.push(bit_offset.wrapping_add(bit) as i32);
                black = !black;
            }
        }
        bit_offset = bit_offset.wrapping_add(64);
    }

    let tail_bits = width - (bit_offset as usize);
    if tail_bits > 0 {
        let byte_start = full_words * 8;
        let tail_bytes = tail_bits.div_ceil(8);
        let mut buf = [0u8; 8];
        buf[..tail_bytes].copy_from_slice(&row[byte_start..byte_start + tail_bytes]);
        let word = u64::from_be_bytes(buf);
        let bits_avail = tail_bits as u32;
        let mut bit = 0u32;
        while bit < bits_avail {
            let remaining = bits_avail - bit;
            let shifted = word << bit;
            let probe = if black { !shifted } else { shifted };
            let run = probe.leading_zeros().min(remaining);
            bit = bit.wrapping_add(run);
            if bit < bits_avail {
                out.push(bit_offset.wrapping_add(bit) as i32);
                black = !black;
            }
        }
    }
}

#[inline(always)]
fn encode_run(writer: &mut FastBitWriter, black_run: bool, mut n: u32) {
    let table = if black_run {
        &black::ENTRIES
    } else {
        &white::ENTRIES
    };
    while n >= 2560 {
        let (_, bits) = table[63 + 2560 / 64];
        writer.write(bits.data, bits.len);
        n -= 2560;
    }
    if n >= 64 {
        let idx = (63 + (n >> 6)) as usize;
        let (_, bits) = table[idx];
        writer.write(bits.data, bits.len);
        n &= 63;
    }
    let (_, bits) = table[n as usize];
    writer.write(bits.data, bits.len);
}

fn encode_g4_row(writer: &mut FastBitWriter, reference: &[i32], current: &[i32], width_i32: i32) {
    let mut black = false;
    let mut p = 0usize;
    let mut cur_pos = 0usize;
    let mut a0 = -1i32;

    while a0 < width_i32 {
        let a1 = current[cur_pos];
        cur_pos = cur_pos.wrapping_add(1);
        loop {
            while reference[p] <= a0 {
                p = p.wrapping_add(2);
            }
            let b1 = reference[p];
            let b2 = reference[p + 1];
            if b2 < a1 {
                writer.write(0b0001, 4);
                a0 = b2;
                p = p.wrapping_add(2);
                continue;
            }
            let delta = a1.wrapping_sub(b1);
            if delta.unsigned_abs() <= 3 {
                match delta {
                    0 => writer.write(0b1, 1),
                    1 => writer.write(0b011, 3),
                    -1 => writer.write(0b010, 3),
                    2 => writer.write(0b000011, 6),
                    -2 => writer.write(0b000010, 6),
                    3 => writer.write(0b0000011, 7),
                    _ => writer.write(0b0000010, 7),
                }
                a0 = a1;
                black = !black;
                if delta >= 0 {
                    p = p.wrapping_add(1);
                } else if p == 0 {
                    p = 1;
                } else {
                    p -= 1;
                    while p >= 2 && reference[p - 2] > a0 {
                        p -= 2;
                    }
                }
            } else {
                let a2 = current[cur_pos];
                cur_pos = cur_pos.wrapping_add(1);
                let start = a0.max(0);
                writer.write(0b001, 3);
                encode_run(writer, black, (a1 - start) as u32);
                encode_run(writer, !black, (a2 - a1) as u32);
                a0 = a2;
            }
            break;
        }
    }
}

/// A Group 4 (`/K -1`) stream of `rows` without the decode-back verification
/// pass, matching `fax::encoder::Encoder` bit-for-bit (including ignoring any
/// non-zero padding bits past `width` on each row).
pub fn encode_ccitt_g4_unverified(rows: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let stride = validate_rows(rows, width, height)?;
    let line_width = u16::try_from(width).map_err(|_| "Bilevel width exceeds CCITT limits")?;
    let width_i32 = i32::from(line_width);
    let mut writer = FastBitWriter::with_capacity((rows.len() / 4).max(4096).div_ceil(8));
    let cap = (width as usize / 4).max(64) + 3;
    let mut reference = Vec::<i32>::with_capacity(cap);
    reference.extend_from_slice(&[width_i32, width_i32, width_i32]);
    let mut ref_len = 0usize;
    let mut current = Vec::<i32>::with_capacity(cap);
    let mut prev_row: Option<&[u8]> = None;

    for row in rows.chunks_exact(stride) {
        if prev_row == Some(row) {
            writer.write_ones(ref_len + 1);
            continue;
        }
        if prev_row.is_none() && row.iter().all(|&b| b == 0) {
            writer.write(0b1, 1);
            prev_row = Some(row);
            continue;
        }
        collect_row_transitions(row, width as usize, &mut current);
        let cur_len = current.len();
        current.extend_from_slice(&[width_i32, width_i32, width_i32]);
        encode_g4_row(&mut writer, &reference, &current, width_i32);
        std::mem::swap(&mut reference, &mut current);
        ref_len = cur_len;
        prev_row = Some(row);
    }
    writer.write(EDFB_HALF.data, EDFB_HALF.len);
    writer.write(EDFB_HALF.data, EDFB_HALF.len);
    Ok(writer.finish())
}

/// A Group 4 (`/K -1`) stream of `rows`, with black coded as black, so a PDF
/// reads it with `/BlackIs1 false` and the default `/Decode [0 1]`.
pub fn encode_ccitt_g4(rows: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let stride = validate_rows(rows, width, height)?;
    let data = encode_ccitt_g4_unverified(rows, width, height)?;
    crate::ccitt::verify_g4_rows_slice(&data, width, stride, rows)?;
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
    use fax::{encoder::Encoder as FaxEncoder, Color, VecWriter};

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

    fn reference_encode_g4(rows: &[u8], width: u32) -> Vec<u8> {
        let stride = (width as usize).div_ceil(8);
        let mut encoder = FaxEncoder::new(VecWriter::new());
        for row in rows.chunks_exact(stride) {
            let pels = (0..width as usize).map(|x| {
                if (row[x / 8] & (0x80 >> (x % 8))) != 0 {
                    Color::Black
                } else {
                    Color::White
                }
            });
            encoder.encode_line(pels, width).unwrap();
        }
        encoder.finish().unwrap().finish()
    }

    #[test]
    fn both_encoders_round_trip_a_non_byte_aligned_bitmap() {
        let rows = checkerboard(13, 9);
        assert!(!encode_ccitt_g4(&rows, 13, 9).unwrap().is_empty());
        assert!(!encode_jbig2_generic(&rows, 13, 9).unwrap().is_empty());
    }

    #[test]
    fn word_level_ccitt_g4_encoder_matches_fax_reference_bit_for_bit() {
        for (width, height) in [(1, 1), (13, 9), (63, 7), (64, 7), (65, 7), (197, 15)] {
            let rows = checkerboard(width, height);
            let actual = encode_ccitt_g4(&rows, width, height).unwrap();
            let expected = reference_encode_g4(&rows, width);
            assert_eq!(actual, expected, "checkerboard {width}x{height}");
        }
        // Wide (>2560px) all-white, all-black, and sparse-black rows.
        let wide_w = 2700u32;
        let wide_stride = (wide_w as usize).div_ceil(8);
        let mut wide_rows = vec![0u8; wide_stride * 4];
        // Row 0: all white; Row 1: all black (masked to exact width).
        for x in 0..wide_w as usize {
            wide_rows[wide_stride + x / 8] |= 0x80 >> (x % 8);
        }
        // Row 2: single black pixel at start and end.
        wide_rows[2 * wide_stride] |= 0x80;
        wide_rows[2 * wide_stride + (wide_w as usize - 1) / 8] |=
            0x80 >> ((wide_w as usize - 1) % 8);
        // Row 3: alternating bits across word boundaries.
        for b in 0..wide_stride {
            wide_rows[3 * wide_stride + b] = 0b1010_1010;
        }
        let tail_bits = (wide_w % 8) as u8;
        if tail_bits != 0 {
            wide_rows[4 * wide_stride - 1] &= 0xFFu8 << (8 - tail_bits);
        }
        assert_eq!(
            encode_ccitt_g4(&wide_rows, wide_w, 4).unwrap(),
            reference_encode_g4(&wide_rows, wide_w)
        );
    }

    /// The grayscale text scan as a bilevel page, black below `threshold`.
    fn text_scan_rows(threshold: u8, tiles: usize) -> (Vec<u8>, u32, u32) {
        use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(
            std::io::Cursor::new(include_bytes!(
                "../../../tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg"
            )),
            DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma),
        );
        let gray = decoder.decode().unwrap();
        let (width, height) = decoder.dimensions().unwrap();
        let (tiled_width, tiled_height) = (width * tiles, height * tiles);
        let stride = tiled_width.div_ceil(8);
        let mut rows = vec![0u8; stride * tiled_height];
        for y in 0..tiled_height {
            for x in 0..tiled_width {
                if gray[(y % height) * width + x % width] < threshold {
                    rows[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        (rows, tiled_width as u32, tiled_height as u32)
    }

    #[test]
    fn word_level_encoder_matches_the_fax_encoder_on_a_real_text_scan() {
        for (threshold, tiles) in [(64, 1), (128, 1), (192, 1), (128, 2)] {
            let (rows, width, height) = text_scan_rows(threshold, tiles);
            assert_eq!(
                encode_ccitt_g4(&rows, width, height).unwrap(),
                reference_encode_g4(&rows, width),
                "threshold {threshold}, {tiles}x{tiles}"
            );
        }
    }

    #[test]
    fn word_level_encoder_matches_the_fax_encoder_on_random_bitmaps() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let widths = [
            1, 2, 7, 8, 9, 31, 63, 64, 65, 127, 128, 129, 191, 1000, 2559, 2560, 2561, 2623, 5200,
        ];
        // Black pixels per 1024, from long white runs past the 2560 make-up
        // code to noise, and runs that flip as rarely as every few hundred pixels.
        for width in widths {
            for density in [0u64, 1, 16, 128, 512, 896, 1023, 1024] {
                for coherent in [false, true] {
                    let height = 12usize;
                    let stride = (width as usize).div_ceil(8);
                    let mut rows = vec![0u8; stride * height];
                    let mut black = false;
                    for y in 0..height {
                        for x in 0..width as usize {
                            let flip = next() % 1024 < density;
                            black = if coherent {
                                black ^ (flip && next() % 64 == 0)
                            } else {
                                flip
                            };
                            if black {
                                rows[y * stride + x / 8] |= 0x80 >> (x % 8);
                            }
                        }
                    }
                    assert_eq!(
                        encode_ccitt_g4(&rows, width, height as u32).unwrap(),
                        reference_encode_g4(&rows, width),
                        "width {width}, density {density}, coherent {coherent}"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_rows_that_do_not_match_their_size() {
        assert!(encode_ccitt_g4(&[0u8; 3], 13, 2).is_err());
        assert!(encode_jbig2_generic(&[0u8; 3], 13, 2).is_err());
    }

    #[test]
    fn unverified_g4_encoder_ignores_dirty_padding_bits_like_fax() {
        let width = 13u32;
        let height = 5u32;
        let stride = (width as usize).div_ceil(8);
        let mut rows = checkerboard(width, height);
        // Set dirty trailing padding bits (low 3 bits of byte 1 on each row).
        for y in 0..height as usize {
            rows[y * stride + 1] |= if y % 2 == 0 { 0b0000_0111 } else { 0b0000_0101 };
        }
        assert_eq!(
            encode_ccitt_g4_unverified(&rows, width, height).unwrap(),
            reference_encode_g4(&rows, width)
        );
    }
}

#[test]
fn streaming_g4_matches_existing_encoder_bytes_and_decodes_exact_rows() {
    for width in [1u32, 7, 8, 9, 63, 64, 65, 133, 1024] {
        let stride = (width as usize).div_ceil(8);
        let h = 19u32;
        let mut bitmap = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..width as usize {
                if (x / 5 + y / 3) % 2 == 0 && y > 1 {
                    bitmap[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let expected = encode_ccitt_g4_unverified(&bitmap, width, h).unwrap();
        let mut streaming = G4RowEncoder::new(Vec::new(), width, h).unwrap();
        for row in bitmap.chunks_exact(stride) {
            streaming.write_row(row).unwrap();
        }
        let actual = streaming.finish().unwrap();
        assert_eq!(actual, expected, "width {width}");
        let mut decoded = Vec::new();
        crate::ccitt::decode_g4_rows_stream(actual.iter().copied().map(Ok), width, h, |row| {
            decoded.extend_from_slice(row);
            Ok(())
        })
        .unwrap();
        assert_eq!(decoded, bitmap);
    }
}

/// Continuous Group 4 encoder accepting one canonical packed black-is-one
/// row at a time. The reference line, partial output bits, and identical-row
/// shortcut survive strip boundaries; only completed bytes leave the writer.
pub struct G4RowEncoder<W: std::io::Write> {
    output: W,
    writer: FastBitWriter,
    reference: Vec<i32>,
    current: Vec<i32>,
    previous: Vec<u8>,
    width: u32,
    height: u32,
    stride: usize,
    rows: u32,
    ref_len: usize,
}

impl<W: std::io::Write> G4RowEncoder<W> {
    pub fn new(output: W, width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 || u16::try_from(width).is_err() {
            return Err("Invalid Group 4 stream dimensions".into());
        }
        let cap = (width as usize / 4).max(64) + 3;
        let mut reference = Vec::with_capacity(cap);
        reference.extend_from_slice(&[width as i32, width as i32, width as i32]);
        Ok(Self {
            output,
            writer: FastBitWriter::with_capacity(4096),
            reference,
            current: Vec::with_capacity(cap),
            previous: Vec::new(),
            width,
            height,
            stride: (width as usize).div_ceil(8),
            rows: 0,
            ref_len: 0,
        })
    }

    pub fn write_row(&mut self, row: &[u8]) -> Result<()> {
        if row.len() != self.stride || self.rows >= self.height {
            return Err("Group 4 stream row does not match dimensions".into());
        }
        if self.rows > 0 && self.previous == row {
            self.writer.write_ones(self.ref_len + 1);
        } else if self.rows == 0 && row.iter().all(|&b| b == 0) {
            self.writer.write(0b1, 1);
        } else {
            collect_row_transitions(row, self.width as usize, &mut self.current);
            self.ref_len = self.current.len();
            let width = self.width as i32;
            self.current.extend_from_slice(&[width, width, width]);
            encode_g4_row(&mut self.writer, &self.reference, &self.current, width);
            std::mem::swap(&mut self.reference, &mut self.current);
        }
        self.previous.clear();
        self.previous.extend_from_slice(row);
        self.rows += 1;
        self.output.write_all(&self.writer.data)?;
        self.writer.data.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        if self.rows != self.height {
            return Err("Group 4 stream is missing rows".into());
        }
        self.writer.write(EDFB_HALF.data, EDFB_HALF.len);
        self.writer.write(EDFB_HALF.data, EDFB_HALF.len);
        self.output.write_all(&self.writer.finish())?;
        Ok(self.output)
    }
}
