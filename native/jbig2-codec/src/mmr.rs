//! Fast ITU-T T.6 (CCITT Group 4 / JBIG2 MMR) row decoder.
//!
//! Shared between JBIG2 MMR generic regions (`pad_bytes = 0`) and TIFF/PDF
//! CCITT Group 4 streams (`pad_bytes = 4`). Callers keep their own dimension
//! limits, padding policy, and error mapping.

use std::{convert::Infallible, io};

use fax::maps::{black, white};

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

/// Packed 7-bit Group 4 / MMR mode lookup table: `(kind << 4) | len`.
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

/// Errors returned by the shared T.6 / MMR row decoder.
#[derive(Debug)]
pub enum MmrError<E = Infallible> {
    Format(&'static str),
    Io(io::Error),
    Callback(E),
}

trait ByteSource {
    fn refill(&mut self, buf: &mut u64, bits: &mut u32) -> bool;
    fn take_io_error(&mut self) -> Option<io::Error> {
        None
    }
}

struct SliceSource<'a> {
    data: &'a [u8],
    pos: usize,
    pad_left: usize,
}

impl ByteSource for SliceSource<'_> {
    #[inline(always)]
    fn refill(&mut self, buf: &mut u64, bits: &mut u32) -> bool {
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
            return true;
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
        true
    }
}

struct IterSource<I> {
    iter: I,
    chunk: [u8; 256],
    pos: usize,
    len: usize,
    eof: bool,
    pad_left: usize,
    io_err: Option<io::Error>,
}

impl<I: Iterator<Item = io::Result<u8>>> IterSource<I> {
    fn fill_chunk(&mut self) -> bool {
        self.pos = 0;
        self.len = 0;
        while self.len < self.chunk.len() {
            match self.iter.next() {
                Some(Ok(b)) => {
                    self.chunk[self.len] = b;
                    self.len += 1;
                }
                Some(Err(err)) => {
                    self.io_err = Some(err);
                    return false;
                }
                None => {
                    self.eof = true;
                    break;
                }
            }
        }
        true
    }
}

impl<I: Iterator<Item = io::Result<u8>>> ByteSource for IterSource<I> {
    #[inline]
    fn refill(&mut self, buf: &mut u64, bits: &mut u32) -> bool {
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
            return true;
        }
        while *bits <= 56 {
            if self.pos < self.len {
                *buf |= u64::from(self.chunk[self.pos]) << (56 - *bits);
                *bits = bits.wrapping_add(8);
                self.pos = self.pos.wrapping_add(1);
            } else if !self.eof {
                if !self.fill_chunk() {
                    return false;
                }
            } else if self.pad_left > 0 {
                *bits = bits.wrapping_add(8);
                self.pad_left -= 1;
            } else {
                break;
            }
        }
        true
    }

    fn take_io_error(&mut self) -> Option<io::Error> {
        self.io_err.take()
    }
}

struct G4BitReader<S> {
    source: S,
    buf: u64,
    bits: u32,
}

impl<S: ByteSource> G4BitReader<S> {
    #[inline]
    fn new<E>(source: S) -> Result<Self, MmrError<E>> {
        let mut reader = Self {
            source,
            buf: 0,
            bits: 0,
        };
        if !reader.source.refill(&mut reader.buf, &mut reader.bits) {
            return Err(reader.finish_error("Invalid CCITT Group 4 data: unexpected EOF"));
        }
        Ok(reader)
    }

    #[inline(always)]
    fn ensure(&mut self) -> bool {
        self.bits >= 16 || self.source.refill(&mut self.buf, &mut self.bits)
    }

    #[cold]
    fn finish_error<E>(&mut self, msg: &'static str) -> MmrError<E> {
        match self.source.take_io_error() {
            Some(err) => MmrError::Io(err),
            None => MmrError::Format(msg),
        }
    }

    #[inline(always)]
    fn consume(&mut self, n: u32) {
        self.buf <<= n;
        self.bits = self.bits.wrapping_sub(n);
    }

    #[inline(always)]
    fn decode_run<const EXT_BITS: u8, const EXT_LEN: usize>(
        &mut self,
        tables: &RunTables<EXT_LEN>,
        invalid_msg: &'static str,
    ) -> Result<u32, &'static str> {
        let mut total = 0u32;
        let ext_shift = 55 - EXT_BITS;
        let ext_mask = (1u64 << EXT_BITS) - 1;
        loop {
            if !self.ensure() {
                return Err(invalid_msg);
            }
            let mut entry = tables.primary[(self.buf >> 55) as usize];
            let mut len = u32::from(entry & 0x0f);
            if len == 0x0f {
                let base = usize::from(entry >> 4);
                entry = tables.ext[base + (((self.buf >> ext_shift) & ext_mask) as usize)];
                len = u32::from(entry & 0x0f);
            }
            if len == 0 || self.bits < len {
                return Err(invalid_msg);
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
    fn decode_horiz_run(&mut self, black: bool) -> Result<u32, &'static str> {
        if black {
            self.decode_run::<4, 512>(
                &BLACK_TABLES,
                "Invalid CCITT Group 4 data: invalid black run code",
            )
        } else {
            self.decode_run::<3, 64>(
                &WHITE_TABLES,
                "Invalid CCITT Group 4 data: invalid white run code",
            )
        }
    }
}

#[inline]
fn decode_rows_with<S: ByteSource, E>(
    source: S,
    width: u32,
    height: usize,
    mut on_row: impl FnMut(usize, &[i32]) -> Result<(), E>,
) -> Result<usize, MmrError<E>> {
    let width_i32 = i32::try_from(width)
        .map_err(|_| MmrError::Format("Invalid CCITT Group 4 data: width exceeds i32"))?;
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
            if !reader.ensure() {
                return Err(reader.finish_error("Invalid CCITT Group 4 data: unexpected EOF"));
            }
            if (reader.buf as i64) < 0 {
                if reader.bits < 1 {
                    return Err(MmrError::Format(
                        "Invalid CCITT Group 4 data: unexpected EOF",
                    ));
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
                return Err(MmrError::Format(
                    "Invalid CCITT Group 4 data: invalid mode code",
                ));
            }

            let packed = MODE_LUT[top7];
            let kind = packed >> 4;
            let len = u32::from(packed & 0x0f);
            if kind == MODE_INVALID || reader.bits < len {
                return Err(MmrError::Format(
                    "Invalid CCITT Group 4 data: invalid mode code",
                ));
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
                            return Err(MmrError::Format(
                                "Invalid CCITT Group 4 data: invalid pass mode",
                            ));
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
                    let a0a1 = reader
                        .decode_horiz_run(black)
                        .map_err(|msg| reader.finish_error(msg))?;
                    let a1a2 = reader
                        .decode_horiz_run(!black)
                        .map_err(|msg| reader.finish_error(msg))?;
                    let a1 = start.checked_add(a0a1).ok_or(MmrError::Format(
                        "Invalid CCITT Group 4 data: horizontal run overflow",
                    ))?;
                    let a2 = a1.checked_add(a1a2).ok_or(MmrError::Format(
                        "Invalid CCITT Group 4 data: horizontal run overflow",
                    ))?;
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
                    return Err(MmrError::Format(
                        "Invalid CCITT Group 4 data: unsupported extension mode",
                    ));
                }
                _ => {
                    return Err(MmrError::Format(
                        "Invalid CCITT Group 4 data: invalid mode code",
                    ));
                }
            }
            if a0 >= width_i32 {
                break;
            }
        }

        if eof {
            return Ok(y);
        }
        on_row(y, &current).map_err(MmrError::Callback)?;
        ref_len = current.len();
        ref_strict = cur_strict;
        current.extend_from_slice(&[width_i32, width_i32, width_i32]);
        std::mem::swap(&mut reference, &mut current);
    }
    Ok(height)
}

/// Decodes up to `height` T.6 / MMR rows from `data`, appending `pad_bytes`
/// virtual zero bytes after the slice. Returns the number of rows decoded
/// before an EOF marker or `height`.
#[inline]
pub fn decode_rows_slice<E>(
    data: &[u8],
    pad_bytes: usize,
    width: u32,
    height: usize,
    on_row: impl FnMut(usize, &[i32]) -> Result<(), E>,
) -> Result<usize, MmrError<E>> {
    let source = SliceSource {
        data,
        pos: 0,
        pad_left: pad_bytes,
    };
    decode_rows_with(source, width, height, on_row)
}

/// Decodes up to `height` T.6 / MMR rows from a fallible byte iterator,
/// appending `pad_bytes` virtual zero bytes after EOF. Returns the number of
/// rows decoded before an EOF marker or `height`.
#[inline]
pub fn decode_rows_iter<E>(
    bytes: impl Iterator<Item = io::Result<u8>>,
    pad_bytes: usize,
    width: u32,
    height: usize,
    on_row: impl FnMut(usize, &[i32]) -> Result<(), E>,
) -> Result<usize, MmrError<E>> {
    let source = IterSource {
        iter: bytes,
        chunk: [0u8; 256],
        pos: 0,
        len: 0,
        eof: false,
        pad_left: pad_bytes,
        io_err: None,
    };
    decode_rows_with(source, width, height, on_row)
}

/// Sets the bits of the black runs that `changes` describe in a zeroed
/// MSB-first bilevel row buffer.
#[inline]
pub fn fill_black_runs_i32(row: &mut [u8], changes: &[i32], width: usize) {
    for run in changes.chunks(2) {
        let start = (run[0] as usize).min(width);
        let end = run.get(1).map_or(width, |&e| (e as usize).min(width));
        if start < end {
            fill_bit_span(row, start, end);
        }
    }
}

/// Sets bits `[start, end)` in an MSB-first bilevel row buffer.
#[inline]
pub fn fill_bit_span(row: &mut [u8], start: usize, end: usize) {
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
