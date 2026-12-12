//! CCITT Modified Huffman, Group 3 (T.4, one- and two-dimensional) and
//! Group 4 (T.6) row decoding for 1-bit TIFF strips.
//!
//! The `tiff` decoder handles neither Modified Huffman, Group 3 nor the bit
//! order of FillOrder 2 strips, so 1-bit CCITT frames are decoded here from
//! their raw strip bytes. Rows come out as packed bitmaps in which a set bit marks a
//! pixel coded black.

use std::io;

use fax::{
    decoder::{DecodeStatus, Group4Decoder},
    maps::{black, mode, white, Mode},
    BitReader, ByteReader,
};

use crate::Result;

/// Zero bytes appended to every strip. A code table peeks up to 13 bits even
/// when the last code of a strip is shorter, and a strip need not end with
/// RTC or EOFB padding.
const STRIP_PADDING_BYTES: usize = 4;
const EOL_BITS: u8 = 12;

fn padded(bytes: impl Iterator<Item = io::Result<u8>>) -> impl Iterator<Item = io::Result<u8>> {
    bytes.chain(std::iter::repeat_n(0, STRIP_PADDING_BYTES).map(Ok))
}

fn validate_destination_layout(width: u32, row_stride: usize, bitmap: &[u8]) -> Result<()> {
    let min_stride = (width as usize).div_ceil(8);
    if row_stride == 0 || row_stride < min_stride {
        return Err("Invalid CCITT destination row stride".into());
    }
    if !bitmap.len().is_multiple_of(row_stride) {
        return Err("Invalid CCITT destination bitmap length".into());
    }
    Ok(())
}

/// Decodes `rows` Group 4 rows into `bitmap`, `row_stride` bytes per row.
///
/// `bitmap` must start zero-initialized; returning an error may leave earlier
/// rows partially written.
pub fn decode_g4_rows(
    bytes: impl Iterator<Item = io::Result<u8>>,
    width: u32,
    row_stride: usize,
    bitmap: &mut [u8],
) -> Result<()> {
    validate_destination_layout(width, row_stride, bitmap)?;
    let mut decoder = Group4Decoder::new(padded(bytes), width)?;
    for row in bitmap.chunks_exact_mut(row_stride) {
        match decoder
            .advance()
            .map_err(|error| format!("Invalid CCITT Group 4 data: {error:?}"))?
        {
            DecodeStatus::Incomplete => fill_black_runs(row, decoder.transition(), width),
            // Encoders may end a strip before its trailing all-white rows.
            DecodeStatus::End => break,
        }
    }
    Ok(())
}

/// Decodes `rows` Group 3 rows into `bitmap`. With `two_dimensional`, each
/// row's EOL is followed by a tag bit that selects one-dimensional (1) or
/// two-dimensional (0) coding against the previous row.
///
/// `bitmap` must start zero-initialized; returning an error may leave earlier
/// rows partially written.
pub fn decode_g3_rows(
    bytes: impl Iterator<Item = io::Result<u8>>,
    width: u32,
    two_dimensional: bool,
    row_stride: usize,
    bitmap: &mut [u8],
) -> Result<()> {
    validate_destination_layout(width, row_stride, bitmap)?;
    let mut reader = ByteReader::new(padded(bytes))?;
    let mut reference = Vec::new();
    let mut current = Vec::new();
    for row in bitmap.chunks_exact_mut(row_stride) {
        skip_fill_and_eol(&mut reader)?;
        current.clear();
        let one_dimensional = !two_dimensional || {
            let tag = reader.peek(1).ok_or("Truncated CCITT Group 3 data")?;
            reader.consume(1)?;
            tag == 1
        };
        if one_dimensional {
            decode_one_dimensional_row(&mut reader, width, &mut current)?;
        } else {
            decode_two_dimensional_row(&mut reader, width, &reference, &mut current)?;
        }
        fill_black_runs(row, &current, width);
        std::mem::swap(&mut reference, &mut current);
    }
    Ok(())
}

/// Decodes Modified Huffman rows (TIFF Compression 2): one-dimensional Group
/// 3 rows without EOL codes, each starting on a byte boundary.
///
/// `bitmap` must start zero-initialized; returning an error may leave earlier
/// rows partially written.
pub fn decode_modified_huffman_rows(
    bytes: impl Iterator<Item = io::Result<u8>>,
    width: u32,
    row_stride: usize,
    bitmap: &mut [u8],
) -> Result<()> {
    validate_destination_layout(width, row_stride, bitmap)?;
    let mut reader = ByteReader::new(padded(bytes))?;
    let mut changes = Vec::new();
    for row in bitmap.chunks_exact_mut(row_stride) {
        changes.clear();
        decode_one_dimensional_row(&mut reader, width, &mut changes)?;
        fill_black_runs(row, &changes, width);
        let to_byte_boundary = reader.bits_to_byte_boundary();
        reader.consume(to_byte_boundary)?;
    }
    Ok(())
}

/// Consumes any zero fill bits and the EOL code in front of a row. Rows
/// without an EOL are accepted as well.
fn skip_fill_and_eol<R: BitReader>(reader: &mut R) -> Result<()>
where
    R::Error: std::error::Error + 'static,
{
    loop {
        match reader.peek(EOL_BITS) {
            Some(0) => reader.consume(1)?,
            Some(1) => return Ok(reader.consume(EOL_BITS)?),
            _ => return Ok(()),
        }
    }
}

fn run_length<R: BitReader>(reader: &mut R, black_run: bool) -> Result<u32> {
    let mut length = 0u32;
    loop {
        let code = if black_run {
            black::decode(reader)
        } else {
            white::decode(reader)
        }
        .ok_or("Invalid CCITT run-length code")?;
        length = length
            .checked_add(u32::from(code))
            .ok_or("Invalid CCITT run length")?;
        // Makeup codes (multiples of 64) are followed by a terminating code.
        if code < 64 {
            return Ok(length);
        }
    }
}

fn push_change(changes: &mut Vec<u32>, position: u32, width: u32) {
    if position < width {
        changes.push(position);
    }
}

fn decode_one_dimensional_row<R: BitReader>(
    reader: &mut R,
    width: u32,
    changes: &mut Vec<u32>,
) -> Result<()> {
    let mut position = 0u32;
    let mut black_run = false;
    while position < width {
        position = position
            .checked_add(run_length(reader, black_run)?)
            .filter(|end| *end <= width)
            .ok_or("CCITT run exceeds the row width")?;
        push_change(changes, position, width);
        black_run = !black_run;
    }
    Ok(())
}

/// The first change on `reference` after `a0` (at or after the row start for
/// the imaginary `a0` before it) that turns the line `to_black` or white,
/// and the change after it. Changes alternate, starting with a turn to black.
///
/// `ref_idx` advances monotonically across a row because `a0` never moves
/// backward.
fn reference_changes(
    reference: &[u32],
    ref_idx: &mut usize,
    a0: Option<u32>,
    to_black: bool,
    width: u32,
) -> (u32, u32) {
    if let Some(a0) = a0 {
        while *ref_idx < reference.len() && reference[*ref_idx] <= a0 {
            *ref_idx += 1;
        }
    }
    let mut b1_index = *ref_idx;
    if b1_index < reference.len() && b1_index.is_multiple_of(2) != to_black {
        b1_index += 1;
    }
    if b1_index < reference.len() {
        (
            reference[b1_index],
            reference.get(b1_index + 1).copied().unwrap_or(width),
        )
    } else {
        (width, width)
    }
}

fn decode_two_dimensional_row<R: BitReader>(
    reader: &mut R,
    width: u32,
    reference: &[u32],
    changes: &mut Vec<u32>,
) -> Result<()> {
    // `None` is the imaginary white pixel in front of the row.
    let mut a0: Option<u32> = None;
    let mut black = false;
    let mut ref_idx = 0usize;
    loop {
        let (b1, b2) = reference_changes(reference, &mut ref_idx, a0, !black, width);
        let start = a0.unwrap_or(0);
        match mode::decode(reader).ok_or("Invalid CCITT Group 3 mode code")? {
            Mode::Pass => a0 = Some(b2),
            Mode::Horizontal => {
                let a1 = start
                    .checked_add(run_length(reader, black)?)
                    .ok_or("CCITT run exceeds the row width")?;
                let a2 = a1
                    .checked_add(run_length(reader, !black)?)
                    .filter(|end| *end <= width)
                    .ok_or("CCITT run exceeds the row width")?;
                push_change(changes, a1, width);
                push_change(changes, a2, width);
                a0 = Some(a2);
            }
            Mode::Vertical(delta) => {
                let a1 = i64::from(b1) + i64::from(delta);
                let after_a0 = a0.map_or(a1 >= 0, |a0| a1 > i64::from(a0));
                if !after_a0 || a1 > i64::from(width) {
                    return Err("Invalid CCITT Group 3 vertical code".into());
                }
                let a1 = a1 as u32;
                push_change(changes, a1, width);
                a0 = Some(a1);
                black = !black;
            }
            Mode::Extension | Mode::EOF => {
                return Err("Unsupported CCITT Group 3 code in a two-dimensional row".into())
            }
        }
        if a0.is_some_and(|a0| a0 >= width) {
            return Ok(());
        }
    }
}

#[inline]
fn fill_bit_span(row: &mut [u8], start: usize, end: usize) {
    debug_assert!(start < end);
    let start_byte = start >> 3;
    let end_minus_one = end - 1;
    let end_byte = end_minus_one >> 3;
    let head_mask = 0xFFu8 >> (start & 7);
    let tail_mask = 0xFFu8 << (7 - (end_minus_one & 7));
    if start_byte == end_byte {
        row[start_byte] |= head_mask & tail_mask;
    } else {
        row[start_byte] |= head_mask;
        row[start_byte + 1..end_byte].fill(0xFF);
        row[end_byte] |= tail_mask;
    }
}

/// Sets the bits of the black runs that `changes` describe. Changes
/// alternate between turning the row black and white, starting white.
/// The destination must have room for `width` bits and be zero-initialized.
pub fn fill_black_runs(row: &mut [u8], changes: &[u32], width: u32) {
    let width_usize = width as usize;
    for run in changes.chunks(2) {
        let start = (run[0] as usize).min(width_usize);
        let end = run
            .get(1)
            .map_or(width_usize, |&end| (end as usize).min(width_usize));
        if start < end {
            fill_bit_span(row, start, end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_black_runs_matches_scalar_across_byte_boundaries() {
        let width = 37u32;
        let stride = (width as usize).div_ceil(8);
        for changes in [
            vec![0, 1],
            vec![3, 7],
            vec![0, 8],
            vec![7, 17],
            vec![1, 36],
            vec![2, 5, 8, 24, 31],
        ] {
            let mut fast = vec![0u8; stride];
            let mut scalar = vec![0u8; stride];
            fill_black_runs(&mut fast, &changes, width);
            for run in changes.chunks(2) {
                let start = run[0] as usize;
                let end = run.get(1).map_or(width, |e| (*e).min(width)) as usize;
                for x in start..end {
                    scalar[x / 8] |= 0x80 >> (x % 8);
                }
            }
            assert_eq!(fast, scalar, "changes={changes:?}");
        }
    }
}
