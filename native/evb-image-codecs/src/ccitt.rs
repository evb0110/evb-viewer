//! CCITT Modified Huffman, Group 3 (T.4, one- and two-dimensional) and
//! Group 4 (T.6) row decoding for 1-bit TIFF strips.
//!
//! The `tiff` decoder handles neither Modified Huffman, Group 3 nor the bit
//! order of FillOrder 2 strips, so 1-bit CCITT frames are decoded here from
//! their raw strip bytes. Rows come out as packed bitmaps in which a set bit marks a
//! pixel coded black.

use std::io;

use fax::{
    maps::{black, mode, white, Mode},
    BitReader, ByteReader,
};

use crate::Result;

/// Zero bytes appended to every strip. A code table peeks up to 13 bits even
/// when the last code of a strip is shorter, and a strip need not end with
/// RTC or EOFB padding.
const STRIP_PADDING_BYTES: usize = 4;
const EOL_BITS: u8 = 12;

const MODE_INVALID: u8 = 0;
const MODE_PASS: u8 = 1;
const MODE_HORIZ: u8 = 2;
const MODE_V0: u8 = 3;
const MODE_V1: u8 = 4;
const MODE_V2: u8 = 5;
const MODE_V3: u8 = 6;
const MODE_VM1: u8 = 7;
const MODE_VM2: u8 = 8;
const MODE_VM3: u8 = 9;
const MODE_EXT: u8 = 10;

/// Packed 7-bit Group 4 mode lookup table: `(kind << 4) | len`.
const MODE_LUT: [u8; 128] = {
    let mut table = [MODE_INVALID; 128];
    let codes: [(u8, u8, u8); 10] = [
        (0b1, 1, MODE_V0),
        (0b011, 3, MODE_V1),
        (0b010, 3, MODE_VM1),
        (0b001, 3, MODE_HORIZ),
        (0b0001, 4, MODE_PASS),
        (0b000011, 6, MODE_V2),
        (0b000010, 6, MODE_VM2),
        (0b0000011, 7, MODE_V3),
        (0b0000010, 7, MODE_VM3),
        (0b0000001, 7, MODE_EXT),
    ];
    let mut idx = 0;
    while idx < codes.len() {
        let (code, len, kind) = codes[idx];
        let shift = 7 - len;
        let base = (code as usize) << shift;
        let count = 1usize << shift;
        let packed = (kind << 4) | len;
        let mut i = 0;
        while i < count {
            table[base + i] = packed;
            i += 1;
        }
        idx += 1;
    }
    table
};

struct RunTables<const EXT_LEN: usize> {
    primary: [u16; 512],
    ext: [u16; EXT_LEN],
}

const fn build_run_tables<const EXT_BITS: u8, const EXT_LEN: usize>(
    entries: &[(u16, fax::Bits)],
) -> RunTables<EXT_LEN> {
    let mut primary = [0u16; 512];
    let mut ext = [0u16; EXT_LEN];
    let ext_stride = 1usize << EXT_BITS;
    let max_bits = 9 + EXT_BITS;
    let mut next_ext = 0usize;

    let mut i = 0;
    while i < entries.len() {
        let (val, bits) = entries[i];
        assert!(bits.len >= 1 && bits.len <= max_bits);
        assert!(val < 4096);
        let packed = (val << 4) | (bits.len as u16);
        if bits.len <= 9 {
            let shift = 9 - bits.len;
            let base = (bits.data as usize) << shift;
            let count = 1usize << shift;
            let mut j = 0;
            while j < count {
                primary[base + j] = packed;
                j += 1;
            }
        } else {
            let extra = bits.len - 9;
            let prefix = (bits.data >> extra) as usize;
            let ext_base = if primary[prefix] == 0 {
                let base = next_ext;
                next_ext += ext_stride;
                assert!(next_ext <= EXT_LEN);
                primary[prefix] = ((base as u16) << 4) | 0x0f;
                base
            } else {
                assert!((primary[prefix] & 0x0f) == 0x0f);
                (primary[prefix] >> 4) as usize
            };
            let suffix_shift = EXT_BITS - extra;
            let suffix = ((bits.data & ((1u16 << extra) - 1)) as usize) << suffix_shift;
            let count = 1usize << suffix_shift;
            let mut j = 0;
            while j < count {
                ext[ext_base + suffix + j] = packed;
                j += 1;
            }
        }
        i += 1;
    }

    RunTables { primary, ext }
}

const WHITE_TABLES: RunTables<64> = build_run_tables::<3, 64>(&white::ENTRIES);
const BLACK_TABLES: RunTables<512> = build_run_tables::<4, 512>(&black::ENTRIES);

trait G4ByteSource {
    fn refill(&mut self, buf: &mut u64, bits: &mut u32) -> Result<()>;
}

struct SliceSource<'a> {
    data: &'a [u8],
    pos: usize,
    pad_left: usize,
}

impl<'a> SliceSource<'a> {
    #[inline]
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            pad_left: STRIP_PADDING_BYTES,
        }
    }
}

impl G4ByteSource for SliceSource<'_> {
    #[inline(always)]
    fn refill(&mut self, buf: &mut u64, bits: &mut u32) -> Result<()> {
        if *bits <= 32 && self.pos + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[self.pos],
                self.data[self.pos + 1],
                self.data[self.pos + 2],
                self.data[self.pos + 3],
            ]);
            *buf |= u64::from(word) << (32 - *bits);
            *bits = bits.wrapping_add(32);
            self.pos = self.pos.wrapping_add(4);
            return Ok(());
        }
        while *bits <= 56 {
            if self.pos < self.data.len() {
                *buf |= u64::from(self.data[self.pos]) << (56 - *bits);
                *bits = bits.wrapping_add(8);
                self.pos = self.pos.wrapping_add(1);
            } else if self.pad_left > 0 {
                *bits = bits.wrapping_add(8);
                self.pad_left -= 1;
            } else {
                break;
            }
        }
        Ok(())
    }
}

struct IterSource<I> {
    iter: I,
    chunk: [u8; 256],
    pos: usize,
    len: usize,
    eof: bool,
    pad_left: usize,
}

impl<I: Iterator<Item = io::Result<u8>>> IterSource<I> {
    fn new(iter: I) -> Self {
        Self {
            iter,
            chunk: [0u8; 256],
            pos: 0,
            len: 0,
            eof: false,
            pad_left: STRIP_PADDING_BYTES,
        }
    }

    fn fill_chunk(&mut self) -> Result<()> {
        self.pos = 0;
        self.len = 0;
        while self.len < self.chunk.len() {
            match self.iter.next() {
                Some(Ok(b)) => {
                    self.chunk[self.len] = b;
                    self.len += 1;
                }
                Some(Err(err)) => return Err(err.into()),
                None => {
                    self.eof = true;
                    break;
                }
            }
        }
        Ok(())
    }
}

impl<I: Iterator<Item = io::Result<u8>>> G4ByteSource for IterSource<I> {
    #[inline]
    fn refill(&mut self, buf: &mut u64, bits: &mut u32) -> Result<()> {
        if *bits <= 32 && self.pos + 4 <= self.len {
            let word = u32::from_be_bytes([
                self.chunk[self.pos],
                self.chunk[self.pos + 1],
                self.chunk[self.pos + 2],
                self.chunk[self.pos + 3],
            ]);
            *buf |= u64::from(word) << (32 - *bits);
            *bits = bits.wrapping_add(32);
            self.pos = self.pos.wrapping_add(4);
            return Ok(());
        }
        while *bits <= 56 {
            if self.pos < self.len {
                *buf |= u64::from(self.chunk[self.pos]) << (56 - *bits);
                *bits = bits.wrapping_add(8);
                self.pos = self.pos.wrapping_add(1);
            } else if !self.eof {
                self.fill_chunk()?;
            } else if self.pad_left > 0 {
                *bits = bits.wrapping_add(8);
                self.pad_left -= 1;
            } else {
                break;
            }
        }
        Ok(())
    }
}

struct G4BitReader<S> {
    source: S,
    buf: u64,
    bits: u32,
}

impl<S: G4ByteSource> G4BitReader<S> {
    #[inline]
    fn new(mut source: S) -> Result<Self> {
        let mut buf = 0u64;
        let mut bits = 0u32;
        source.refill(&mut buf, &mut bits)?;
        Ok(Self { source, buf, bits })
    }

    #[inline(always)]
    fn ensure(&mut self) -> Result<()> {
        if self.bits < 16 {
            self.source.refill(&mut self.buf, &mut self.bits)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn consume(&mut self, n: u32) {
        self.buf = if n == 64 { 0 } else { self.buf << n };
        self.bits = self.bits.wrapping_sub(n);
    }

    #[inline(always)]
    fn decode_white_run(&mut self) -> Result<u32> {
        let mut total = 0u32;
        loop {
            self.ensure()?;
            let mut entry = WHITE_TABLES.primary[(self.buf >> 55) as usize];
            let mut len = u32::from(entry & 0x0f);
            if len == 0x0f {
                let base = usize::from(entry >> 4);
                entry = WHITE_TABLES.ext[base + (((self.buf >> 52) & 0x07) as usize)];
                len = u32::from(entry & 0x0f);
            }
            if len == 0 || self.bits < len {
                return Err("Invalid CCITT Group 4 data: invalid white run code".into());
            }
            self.consume(len);
            let run = u32::from(entry >> 4);
            total = total
                .checked_add(run)
                .ok_or("Invalid CCITT Group 4 data: run length overflow")?;
            if run < 64 {
                return Ok(total);
            }
        }
    }

    #[inline(always)]
    fn decode_black_run(&mut self) -> Result<u32> {
        let mut total = 0u32;
        loop {
            self.ensure()?;
            let mut entry = BLACK_TABLES.primary[(self.buf >> 55) as usize];
            let mut len = u32::from(entry & 0x0f);
            if len == 0x0f {
                let base = usize::from(entry >> 4);
                entry = BLACK_TABLES.ext[base + (((self.buf >> 51) & 0x0f) as usize)];
                len = u32::from(entry & 0x0f);
            }
            if len == 0 || self.bits < len {
                return Err("Invalid CCITT Group 4 data: invalid black run code".into());
            }
            self.consume(len);
            let run = u32::from(entry >> 4);
            total = total
                .checked_add(run)
                .ok_or("Invalid CCITT Group 4 data: run length overflow")?;
            if run < 64 {
                return Ok(total);
            }
        }
    }
}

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

fn decode_g4_rows_with<S: G4ByteSource>(
    source: S,
    width: u32,
    height: usize,
    mut on_row: impl FnMut(usize, &[i32]) -> Result<()>,
) -> Result<usize> {
    let width_i32 =
        i32::try_from(width).map_err(|_| "Invalid CCITT Group 4 data: width exceeds i32")?;
    let mut reader = G4BitReader::new(source)?;
    let cap = (width as usize / 4).max(64) + 3;
    let mut reference = Vec::<i32>::with_capacity(cap);
    reference.extend_from_slice(&[width_i32, width_i32, width_i32]);
    let mut ref_len = 0usize;
    let mut ref_strict = true;
    let mut current = Vec::<i32>::with_capacity(cap);

    for y in 0..height {
        current.clear();
        let mut p = 0usize;
        let mut a0 = -1i32;
        let mut black = false;
        let mut eof = false;
        let mut cur_strict = true;
        let mut last_pushed = -1i32;

        loop {
            reader.ensure()?;
            if (reader.buf as i64) < 0 {
                if reader.bits < 1 {
                    return Err("Invalid CCITT Group 4 data: unexpected EOF".into());
                }
                while reference[p] <= a0 {
                    p = p.wrapping_add(2);
                }
                if p >= ref_len {
                    reader.consume(1);
                    break;
                }
                let ones = (!reader.buf).leading_zeros().min(reader.bits) as usize;
                if ref_strict && ones >= 2 {
                    let avail = ref_len - p;
                    if ones > avail {
                        cur_strict &= reference[p] > last_pushed;
                        current.extend_from_slice(&reference[p..ref_len]);
                        reader.consume((avail + 1) as u32);
                        break;
                    }
                    cur_strict &= reference[p] > last_pushed;
                    current.extend_from_slice(&reference[p..p + ones]);
                    p = p.wrapping_add(ones);
                    last_pushed = reference[p - 1];
                    a0 = last_pushed;
                    black ^= (ones & 1) != 0;
                    reader.consume(ones as u32);
                    continue;
                }
                reader.consume(1);
                let a1 = reference[p];
                cur_strict &= a1 > last_pushed;
                last_pushed = a1;
                current.push(a1);
                a0 = a1;
                p = p.wrapping_add(1);
                black = !black;
                continue;
            }

            let top7 = (reader.buf >> 57) as usize;
            if top7 == 0 {
                if reader.bits >= 7 {
                    reader.consume(reader.bits.min(12));
                    eof = true;
                    break;
                }
                return Err("Invalid CCITT Group 4 data: invalid mode code".into());
            }

            let packed = MODE_LUT[top7];
            let kind = packed >> 4;
            let len = u32::from(packed & 0x0f);
            if kind == MODE_INVALID || reader.bits < len {
                return Err("Invalid CCITT Group 4 data: invalid mode code".into());
            }
            reader.consume(len);

            match kind {
                MODE_PASS => {
                    while reference[p] <= a0 {
                        p = p.wrapping_add(2);
                    }
                    if p >= ref_len {
                        if a0 < 0 {
                            a0 = 0;
                        } else {
                            return Err("Invalid CCITT Group 4 data: invalid pass mode".into());
                        }
                    } else if p + 1 < ref_len {
                        a0 = reference[p + 1];
                        p = p.wrapping_add(2);
                    } else {
                        if a0 < 0 {
                            a0 = 0;
                        }
                        p = p.wrapping_add(2);
                        if p > ref_len + 1 {
                            p = ref_len + usize::from(((ref_len & 1) == 0) == black);
                        }
                    }
                }
                MODE_HORIZ => {
                    let start = a0.max(0) as u32;
                    let a0a1 = if black {
                        reader.decode_black_run()?
                    } else {
                        reader.decode_white_run()?
                    };
                    let a1a2 = if black {
                        reader.decode_white_run()?
                    } else {
                        reader.decode_black_run()?
                    };
                    let a1 = start
                        .checked_add(a0a1)
                        .ok_or("Invalid CCITT Group 4 data: horizontal run overflow")?;
                    let a2 = a1
                        .checked_add(a1a2)
                        .ok_or("Invalid CCITT Group 4 data: horizontal run overflow")?;
                    if a1 < width {
                        let a1_i = a1 as i32;
                        cur_strict &= a1_i > last_pushed;
                        last_pushed = a1_i;
                        current.push(a1_i);
                    }
                    if a2 >= width {
                        break;
                    }
                    let a2_i = a2 as i32;
                    cur_strict &= a2_i > last_pushed;
                    last_pushed = a2_i;
                    current.push(a2_i);
                    a0 = a2_i;
                }
                MODE_V1 | MODE_V2 | MODE_V3 | MODE_VM1 | MODE_VM2 | MODE_VM3 => {
                    let delta: i32 = match kind {
                        MODE_V1 => 1,
                        MODE_V2 => 2,
                        MODE_V3 => 3,
                        MODE_VM1 => -1,
                        MODE_VM2 => -2,
                        _ => -3,
                    };
                    while reference[p] <= a0 {
                        p = p.wrapping_add(2);
                    }
                    let a1 = reference[p].wrapping_add(delta);
                    if a1 < 0 || a1 > width_i32 {
                        break;
                    }
                    if a1 < width_i32 {
                        cur_strict &= a1 > last_pushed;
                        last_pushed = a1;
                        current.push(a1);
                    }
                    a0 = a1;
                    black = !black;
                    if a0 >= width_i32 {
                        break;
                    }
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
                }
                MODE_EXT => {
                    return Err("Invalid CCITT Group 4 data: unsupported extension mode".into());
                }
                _ => return Err("Invalid CCITT Group 4 data: invalid mode code".into()),
            }
            if a0 >= width_i32 {
                break;
            }
        }

        if eof {
            return Ok(y);
        }
        on_row(y, &current)?;
        ref_len = current.len();
        ref_strict = cur_strict;
        current.extend_from_slice(&[width_i32, width_i32, width_i32]);
        std::mem::swap(&mut reference, &mut current);
    }
    Ok(height)
}

#[inline]
fn fill_black_runs_i32(row: &mut [u8], changes: &[i32], width: usize) {
    for run in changes.chunks(2) {
        let start = (run[0] as usize).min(width);
        let end = run.get(1).map_or(width, |&e| (e as usize).min(width));
        if start < end {
            fill_bit_span(row, start, end);
        }
    }
}

fn decode_g4_impl<S: G4ByteSource>(
    source: S,
    width: u32,
    row_stride: usize,
    bitmap: &mut [u8],
) -> Result<()> {
    validate_destination_layout(width, row_stride, bitmap)?;
    let height = bitmap.len() / row_stride;
    let width_usize = width as usize;
    decode_g4_rows_with(source, width, height, |y, changes| {
        let row = &mut bitmap[y * row_stride..(y + 1) * row_stride];
        fill_black_runs_i32(row, changes, width_usize);
        Ok(())
    })?;
    Ok(())
}

/// Fast slice-backed Group 4 decoder.
pub fn decode_g4_rows_slice(
    bytes: &[u8],
    width: u32,
    row_stride: usize,
    bitmap: &mut [u8],
) -> Result<()> {
    decode_g4_impl(SliceSource::new(bytes), width, row_stride, bitmap)
}

/// Decodes a Group 4 stream row-by-row into a single L1-resident row buffer
/// and verifies every byte against `expected_rows` without allocating a full
/// decoded bitmap.
pub(crate) fn verify_g4_rows_slice(
    bytes: &[u8],
    width: u32,
    row_stride: usize,
    expected_rows: &[u8],
) -> Result<()> {
    validate_destination_layout(width, row_stride, expected_rows)?;
    let height = expected_rows.len() / row_stride;
    let width_usize = width as usize;
    let mut row_buf = vec![0u8; row_stride];
    let decoded_rows =
        decode_g4_rows_with(SliceSource::new(bytes), width, height, |y, changes| {
            if !changes.is_empty() {
                fill_black_runs_i32(&mut row_buf, changes, width_usize);
            }
            let expected = &expected_rows[y * row_stride..(y + 1) * row_stride];
            if row_buf != expected {
                return Err("CCITT Group 4 encoding did not reproduce its bitmap".into());
            }
            if !changes.is_empty() {
                row_buf.fill(0);
            }
            Ok(())
        })?;
    if decoded_rows < height
        && expected_rows[decoded_rows * row_stride..]
            .iter()
            .any(|&b| b != 0)
    {
        return Err("CCITT Group 4 encoding did not reproduce its bitmap".into());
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
    decode_g4_impl(IterSource::new(bytes), width, row_stride, bitmap)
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
        if start_byte + 1 < end_byte {
            row[start_byte + 1..end_byte].fill(0xFF);
        }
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

/// Decode a Group 4 stream using the same checked transition decoder as
/// decode_g4_rows, without allocating the full image. Early permitted EOFB
/// retains the existing trailing-white-row interpretation.
pub fn decode_g4_rows_stream(
    bytes: impl Iterator<Item = io::Result<u8>>,
    width: u32,
    height: u32,
    mut on_row: impl FnMut(&mut [u8]) -> Result<()>,
) -> Result<usize> {
    if width == 0 || height == 0 {
        return Err("Invalid Group 4 stream dimensions".into());
    }
    let mut row = vec![0u8; (width as usize).div_ceil(8)];
    let decoded = decode_g4_rows_with(
        IterSource::new(bytes),
        width,
        height as usize,
        |_, changes| {
            row.fill(0);
            fill_black_runs_i32(&mut row, changes, width as usize);
            on_row(&mut row)
        },
    )?;
    for _ in decoded..height as usize {
        row.fill(0);
        on_row(&mut row)?;
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g4_bit_reader_consumes_a_full_word_without_retaining_bits() {
        // IterSource fills its initial 64-bit reservoir in one refill.
        let bytes = [0xff; 16];
        let mut reader = G4BitReader::new(IterSource::new(bytes.into_iter().map(Ok))).unwrap();
        assert_eq!(reader.bits, 64);
        assert_eq!(reader.buf, u64::MAX);
        reader.consume(64);
        assert_eq!(reader.bits, 0);
        assert_eq!(reader.buf, 0);
        reader.ensure().unwrap();
        assert_eq!(reader.bits, 32);
        assert_eq!(reader.buf, 0xffff_ffff_0000_0000);
    }

    #[test]
    fn repeated_transition_dense_g4_rows_decode_exactly() {
        // Alternating narrow stripes give long valid runs of V(0) codes on
        // identical subsequent scanlines, spanning bit-reader word boundaries.
        for width in [257u32, 1024, 2330] {
            let height = 80u32;
            let stride = (width as usize).div_ceil(8);
            let mut bitmap = vec![0u8; stride * height as usize];
            for (y, row) in bitmap.chunks_exact_mut(stride).enumerate() {
                for x in 0..width as usize {
                    if (x / 2 + y / 40) % 2 != 0 {
                        row[x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            let mut encoder = crate::bilevel::G4RowEncoder::new(Vec::new(), width, height).unwrap();
            for row in bitmap.chunks_exact(stride) {
                encoder.write_row(row).unwrap();
            }
            let encoded = encoder.finish().unwrap();
            let mut whole = vec![0u8; bitmap.len()];
            decode_g4_rows_slice(&encoded, width, stride, &mut whole).unwrap();
            assert_eq!(whole, bitmap, "slice width {width}");
            let mut streamed = Vec::new();
            let rows =
                decode_g4_rows_stream(encoded.iter().copied().map(Ok), width, height, |row| {
                    streamed.extend_from_slice(row);
                    Ok(())
                })
                .unwrap();
            assert_eq!(rows, height as usize);
            assert_eq!(streamed, bitmap, "stream width {width}");
        }
    }

    #[test]
    fn decode_g4_accepts_unterminated_zero_padded_strips_like_fax() {
        // Matches `fax::Group4Decoder`: 7+ zero padding bits after a strip
        // without an explicit EOFB signal end-of-strip, leaving trailing rows
        // white (zeroed).
        let width = 32u32;
        let stride = 4usize;
        for strip in [&[][..], &[0xFF][..], &[0xFF, 0x00, 0x10, 0x01][..]] {
            let mut slice_out = vec![0u8; stride * 8];
            decode_g4_rows_slice(strip, width, stride, &mut slice_out).unwrap();
            let mut iter_out = vec![0u8; stride * 8];
            decode_g4_rows(strip.iter().map(|&b| Ok(b)), width, stride, &mut iter_out).unwrap();
            assert_eq!(slice_out, vec![0u8; stride * 8]);
            assert_eq!(iter_out, slice_out);
        }
    }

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
