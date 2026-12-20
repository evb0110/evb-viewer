use crate::{
    arith::{Decoder, Encoder},
    Jbig2Error, OwnedBilevel,
};
use fax::maps::{black, white};

const CONTEXT_COUNT: usize = 1 << 16;
const TPGD_CONTEXT: u16 = 0x9b25;

/// Upper bound on synthesized (stuffed) bytes an intact arithmetic stream needs
/// while draining the C register at its terminating marker. The MQ decoder
/// reads at most two synthetic bytes past the real payload during termination
/// (T.88 Annex E), so a conformant stream stuffs at most twice regardless of
/// image size; this was confirmed empirically across thousands of random
/// streams from 1x1 to 400x400. A truncation that leans on the appended marker
/// to fabricate missing arithmetic bytes stuffs more, so anything above this
/// bound is a padded-state decode.
const MAX_FLUSH_STUFFED_BYTES: u32 = 2;

#[inline(always)]
fn read_u64_ne(slice: &[u8], offset: usize) -> u64 {
    let bytes: [u8; 8] = match slice[offset..offset + 8].try_into() {
        Ok(b) => b,
        Err(_) => unreachable!(),
    };
    u64::from_ne_bytes(bytes)
}

#[inline]
fn scan_zero_run_encode(
    current: &[u8],
    above0: &[u8],
    above1: &[u8],
    start: usize,
    full_bytes: usize,
    stride: usize,
) -> usize {
    let mut end = start + 1;
    while end + 8 <= full_bytes {
        let w = read_u64_ne(current, end) | read_u64_ne(above0, end) | read_u64_ne(above1, end);
        if w != 0 {
            break;
        }
        end += 8;
    }
    if end > start + 1 {
        let n_a0 = if end < stride { above0[end] } else { 0 };
        let n_a1 = if end < stride { above1[end] } else { 0 };
        if (n_a0 & 0xe0) != 0 || (n_a1 & 0xf0) != 0 {
            return end - 1;
        }
    }
    while end < full_bytes {
        if current[end] != 0 || above0[end] != 0 || above1[end] != 0 {
            break;
        }
        let n_a0 = if end + 1 < stride { above0[end + 1] } else { 0 };
        let n_a1 = if end + 1 < stride { above1[end + 1] } else { 0 };
        if (n_a0 & 0xe0) != 0 || (n_a1 & 0xf0) != 0 {
            break;
        }
        end += 1;
    }
    end
}

#[inline]
fn scan_one_run_encode(
    current: &[u8],
    above0: &[u8],
    above1: &[u8],
    start: usize,
    full_bytes: usize,
    stride: usize,
) -> usize {
    let mut end = start + 1;
    while end + 8 <= full_bytes {
        let w = read_u64_ne(current, end) & read_u64_ne(above0, end) & read_u64_ne(above1, end);
        if w != u64::MAX {
            break;
        }
        end += 8;
    }
    if end > start + 1 {
        let n_a0 = if end < stride { above0[end] } else { 0 };
        let n_a1 = if end < stride { above1[end] } else { 0 };
        if (n_a0 & 0xe0) != 0xe0 || (n_a1 & 0xf0) != 0xf0 {
            return end - 1;
        }
    }
    while end < full_bytes {
        if current[end] != 0xff || above0[end] != 0xff || above1[end] != 0xff {
            break;
        }
        let n_a0 = if end + 1 < stride { above0[end + 1] } else { 0 };
        let n_a1 = if end + 1 < stride { above1[end + 1] } else { 0 };
        if (n_a0 & 0xe0) != 0xe0 || (n_a1 & 0xf0) != 0xf0 {
            break;
        }
        end += 1;
    }
    end
}

#[inline]
fn scan_zero_run_above(
    above0: &[u8],
    above1: &[u8],
    start: usize,
    full_bytes: usize,
    stride: usize,
) -> usize {
    let mut end = start + 1;
    while end + 8 <= full_bytes {
        let w = read_u64_ne(above0, end) | read_u64_ne(above1, end);
        if w != 0 {
            break;
        }
        end += 8;
    }
    if end > start + 1 {
        let n_a0 = if end < stride { above0[end] } else { 0 };
        let n_a1 = if end < stride { above1[end] } else { 0 };
        if (n_a0 & 0xe0) != 0 || (n_a1 & 0xf0) != 0 {
            return end - 1;
        }
    }
    while end < full_bytes {
        if above0[end] != 0 || above1[end] != 0 {
            break;
        }
        let n_a0 = if end + 1 < stride { above0[end + 1] } else { 0 };
        let n_a1 = if end + 1 < stride { above1[end + 1] } else { 0 };
        if (n_a0 & 0xe0) != 0 || (n_a1 & 0xf0) != 0 {
            break;
        }
        end += 1;
    }
    end
}

#[inline]
fn scan_one_run_above(
    above0: &[u8],
    above1: &[u8],
    start: usize,
    full_bytes: usize,
    stride: usize,
) -> usize {
    let mut end = start + 1;
    while end + 8 <= full_bytes {
        let w = read_u64_ne(above0, end) & read_u64_ne(above1, end);
        if w != u64::MAX {
            break;
        }
        end += 8;
    }
    if end > start + 1 {
        let n_a0 = if end < stride { above0[end] } else { 0 };
        let n_a1 = if end < stride { above1[end] } else { 0 };
        if (n_a0 & 0xe0) != 0xe0 || (n_a1 & 0xf0) != 0xf0 {
            return end - 1;
        }
    }
    while end < full_bytes {
        if above0[end] != 0xff || above1[end] != 0xff {
            break;
        }
        let n_a0 = if end + 1 < stride { above0[end + 1] } else { 0 };
        let n_a1 = if end + 1 < stride { above1[end + 1] } else { 0 };
        if (n_a0 & 0xe0) != 0xe0 || (n_a1 & 0xf0) != 0xf0 {
            break;
        }
        end += 1;
    }
    end
}

pub(crate) fn encode(width: u32, height: u32, rows: &[u8], stride: usize) -> Vec<u8> {
    let mut coder = Encoder::new();
    let mut contexts_vec = vec![0u8; CONTEXT_COUNT];
    let contexts: &mut [u8; CONTEXT_COUNT] = match contexts_vec.as_mut_slice().try_into() {
        Ok(arr) => arr,
        Err(_) => unreachable!(),
    };
    let mut ltp = false;
    let width = width as usize;
    let full_bytes = width >> 3;
    let tail_bits = width & 7;
    let zero_row = vec![0u8; stride];

    for y in 0..height as usize {
        let row_start = y * stride;
        let current = &rows[row_start..row_start + stride];
        let duplicate = y > 0 && current == &rows[row_start - stride..row_start];
        let sltp = if duplicate { !ltp } else { ltp };
        ltp = duplicate;
        coder.encode_u16(contexts, TPGD_CONTEXT, u8::from(sltp));
        if ltp {
            continue;
        }

        let above0 = if y >= 2 {
            &rows[row_start - 2 * stride..row_start - stride]
        } else {
            &zero_row
        };
        let above1 = if y >= 1 {
            &rows[row_start - stride..row_start]
        } else {
            &zero_row
        };
        let mut ctx = initial_context(above0, above1);

        let mut byte_idx = 0;
        while byte_idx < full_bytes {
            let next_a0 = if byte_idx + 1 < stride {
                above0[byte_idx + 1]
            } else {
                0
            };
            let next_a1 = if byte_idx + 1 < stride {
                above1[byte_idx + 1]
            } else {
                0
            };
            let cur_byte = current[byte_idx];
            let next_c1 = (((u16::from(above0[byte_idx]) << 8) | u16::from(next_a0)) >> 5) as u8;
            let next_c2 = (((u16::from(above1[byte_idx]) << 8) | u16::from(next_a1)) >> 4) as u8;

            if ctx == 0 && cur_byte == 0 && next_c1 == 0 && next_c2 == 0 {
                let end =
                    scan_zero_run_encode(current, above0, above1, byte_idx, full_bytes, stride);
                coder.encode_zero_run_ctx0(contexts, (end - byte_idx) << 3);
                byte_idx = end;
                continue;
            }
            if ctx == 0xffff && cur_byte == 0xff && next_c1 == 0xff && next_c2 == 0xff {
                let end =
                    scan_one_run_encode(current, above0, above1, byte_idx, full_bytes, stride);
                coder.encode_one_run_ctx_ffff(contexts, (end - byte_idx) << 3);
                byte_idx = end;
                continue;
            }

            ctx = coder.encode_byte(contexts, ctx, cur_byte, next_c1, next_c2);
            byte_idx += 1;
        }

        if tail_bits > 0 {
            let mut cur = current[full_bytes];
            let mut n1 = u16::from(above0[full_bytes] << 3) << 4;
            let mut n2 = above1[full_bytes] << 4;
            for _ in 0..tail_bits {
                let bit = cur >> 7;
                coder.encode_u16(contexts, ctx, bit);
                ctx = ((ctx << 1) & 0xf7ee)
                    | (n1 & 0x0800)
                    | u16::from((n2 >> 3) & 0x10)
                    | u16::from(bit);
                cur <<= 1;
                n1 <<= 1;
                n2 <<= 1;
            }
        }
    }
    coder.finish()
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn decode_row(
    coder: &mut Decoder<'_>,
    contexts: &mut [u8; CONTEXT_COUNT],
    above0: &[u8],
    above1: &[u8],
    current: &mut [u8],
    full_bytes: usize,
    tail_bits: usize,
    stride: usize,
) {
    let mut ctx = initial_context(above0, above1);
    let mut byte_idx = 0;
    let mut zero_above_end = 0usize;
    let mut ones_above_end = 0usize;
    while byte_idx < full_bytes {
        let next_a0 = if byte_idx + 1 < stride {
            above0[byte_idx + 1]
        } else {
            0
        };
        let next_a1 = if byte_idx + 1 < stride {
            above1[byte_idx + 1]
        } else {
            0
        };
        let next_c1 = (((u16::from(above0[byte_idx]) << 8) | u16::from(next_a0)) >> 5) as u8;
        let next_c2 = (((u16::from(above1[byte_idx]) << 8) | u16::from(next_a1)) >> 4) as u8;

        if ctx == 0 && next_c1 == 0 && next_c2 == 0 {
            let run_start = byte_idx;
            let run_end = if zero_above_end > byte_idx {
                zero_above_end
            } else {
                let end = scan_zero_run_above(above0, above1, byte_idx, full_bytes, stride);
                zero_above_end = end;
                end
            };
            let run_bytes = run_end - run_start;
            let (zero_bits, hit_one) = coder.decode_zero_run_ctx0(contexts, run_bytes << 3);
            if !hit_one {
                byte_idx = run_end;
                continue;
            }
            byte_idx = run_start + (zero_bits >> 3);
            let bit_in_byte = zero_bits & 7;
            let mut out_byte = 1u8;
            ctx = 1;
            for _ in (bit_in_byte + 1)..8 {
                let bit = coder.decode_u16(contexts, ctx);
                out_byte = (out_byte << 1) | bit;
                ctx = ((ctx << 1) & 0x000e) | u16::from(bit);
            }
            current[byte_idx] = out_byte;
            byte_idx += 1;
            continue;
        }

        if ctx == 0xffff && next_c1 == 0xff && next_c2 == 0xff {
            let run_start = byte_idx;
            let run_end = if ones_above_end > byte_idx {
                ones_above_end
            } else {
                let end = scan_one_run_above(above0, above1, byte_idx, full_bytes, stride);
                ones_above_end = end;
                end
            };
            let run_bytes = run_end - run_start;
            let (one_bits, hit_zero) = coder.decode_one_run_ctx_ffff(contexts, run_bytes << 3);
            if !hit_zero {
                current[run_start..run_end].fill(0xff);
                byte_idx = run_end;
                continue;
            }
            let full_one_bytes = one_bits >> 3;
            if full_one_bytes > 0 {
                current[run_start..run_start + full_one_bytes].fill(0xff);
            }
            byte_idx = run_start + full_one_bytes;
            let bit_in_byte = one_bits & 7;
            let mut out_byte = (((1u16 << bit_in_byte) - 1) as u8) << 1;
            ctx = 0xfffe;
            for _ in (bit_in_byte + 1)..8 {
                let bit = coder.decode_u16(contexts, ctx);
                out_byte = (out_byte << 1) | bit;
                ctx = 0xfff0 | ((ctx << 1) & 0x000e) | u16::from(bit);
            }
            current[byte_idx] = out_byte;
            byte_idx += 1;
            continue;
        }

        let (out_byte, next_ctx) = coder.decode_byte(contexts, ctx, next_c1, next_c2);
        ctx = next_ctx;
        current[byte_idx] = out_byte;
        byte_idx += 1;
    }

    if tail_bits > 0 {
        let mut n1 = u16::from(above0[full_bytes] << 3) << 4;
        let mut n2 = above1[full_bytes] << 4;
        let mut out_byte = 0u8;
        for shift in (8 - tail_bits..8).rev() {
            let bit = coder.decode_u16(contexts, ctx);
            out_byte |= bit << shift;
            ctx = ((ctx << 1) & 0xf7ee)
                | (n1 & 0x0800)
                | u16::from((n2 >> 3) & 0x10)
                | u16::from(bit);
            n1 <<= 1;
            n2 <<= 1;
        }
        current[full_bytes] = out_byte;
    }
}

pub(crate) fn decode(
    width: u32,
    height: u32,
    stride: usize,
    data: &[u8],
    typical_prediction: bool,
    require_canonical_arithmetic: bool,
) -> Result<OwnedBilevel, Jbig2Error> {
    if data.len() < 2 || !data.ends_with(&[0xff, 0xac]) {
        return Err(Jbig2Error::InvalidArithmeticData);
    }
    let mut coder = Decoder::new(data).ok_or(Jbig2Error::InvalidArithmeticData)?;
    let mut contexts_vec = vec![0u8; CONTEXT_COUNT];
    let contexts: &mut [u8; CONTEXT_COUNT] = match contexts_vec.as_mut_slice().try_into() {
        Ok(arr) => arr,
        Err(_) => unreachable!(),
    };
    let mut rows = allocate_zeroed(stride, height)?;
    let mut ltp = false;
    let pixel_width = width as usize;
    let full_bytes = pixel_width >> 3;
    let tail_bits = pixel_width & 7;
    let zero_row = vec![0u8; stride];

    for y in 0..height as usize {
        if typical_prediction {
            ltp ^= coder.decode_u16(contexts, TPGD_CONTEXT) != 0;
        }
        let (before, current_and_after) = rows.split_at_mut(y * stride);
        if ltp {
            if y > 0 {
                current_and_after[..stride].copy_from_slice(&before[(y - 1) * stride..y * stride]);
            }
            continue;
        }

        let current = &mut current_and_after[..stride];
        let above0 = if y >= 2 {
            &before[(y - 2) * stride..(y - 1) * stride]
        } else {
            &zero_row
        };
        let above1 = if y >= 1 {
            &before[(y - 1) * stride..y * stride]
        } else {
            &zero_row
        };
        decode_row(
            &mut coder, contexts, above0, above1, current, full_bytes, tail_bits, stride,
        );
    }

    // A complete stream reaches its terminating `ff ac` marker only for the
    // final C-register flush, which stuffs at most two synthesized bytes
    // regardless of image size. A truncated payload with a marker appended
    // forces the decoder to fabricate the missing arithmetic bytes, producing
    // pixels from padded state. The canonical decoder catches this by
    // re-encoding, but the source decoder disables that check, so reject a
    // stream that leans on more than a small flush budget of stuffed bytes.
    if coder.stuffed() > MAX_FLUSH_STUFFED_BYTES {
        return Err(Jbig2Error::Truncated);
    }

    if require_canonical_arithmetic && encode(width, height, &rows, stride) != data {
        return Err(Jbig2Error::InvalidArithmeticData);
    }

    Ok(OwnedBilevel {
        width,
        height,
        rows,
    })
}

/// Decodes a generic arithmetic stream row-by-row into a 3-row L1 ring buffer
/// and verifies every decoded byte against `expected_rows` without allocating a
/// full bitmap.
pub(crate) fn verify_decode(
    width: u32,
    height: u32,
    stride: usize,
    data: &[u8],
    typical_prediction: bool,
    expected_rows: &[u8],
) -> Result<(), Jbig2Error> {
    if data.len() < 2 || !data.ends_with(&[0xff, 0xac]) {
        return Err(Jbig2Error::InvalidArithmeticData);
    }
    let mut coder = Decoder::new(data).ok_or(Jbig2Error::InvalidArithmeticData)?;
    let mut contexts_vec = vec![0u8; CONTEXT_COUNT];
    let contexts: &mut [u8; CONTEXT_COUNT] = match contexts_vec.as_mut_slice().try_into() {
        Ok(arr) => arr,
        Err(_) => unreachable!(),
    };
    let mut ring = [vec![0u8; stride], vec![0u8; stride], vec![0u8; stride]];
    let mut ltp = false;
    let pixel_width = width as usize;
    let full_bytes = pixel_width >> 3;
    let tail_bits = pixel_width & 7;

    for y in 0..height as usize {
        if typical_prediction {
            ltp ^= coder.decode_u16(contexts, TPGD_CONTEXT) != 0;
        }
        let cur_slot = y % 3;
        let above1_slot = (y + 2) % 3;
        let above0_slot = (y + 1) % 3;
        let (r0, rest) = ring.split_at_mut(1);
        let (r1, r2) = rest.split_at_mut(1);
        let (current, above0, above1): (&mut [u8], &[u8], &[u8]) = match cur_slot {
            0 => (&mut r0[0], &r1[0], &r2[0]),
            1 => (&mut r1[0], &r2[0], &r0[0]),
            _ => (&mut r2[0], &r0[0], &r1[0]),
        };
        let _ = (above0_slot, above1_slot);
        if ltp {
            if y > 0 {
                current.copy_from_slice(above1);
            } else {
                current.fill(0);
            }
        } else {
            current.fill(0);
            decode_row(
                &mut coder, contexts, above0, above1, current, full_bytes, tail_bits, stride,
            );
        }
        let expected = &expected_rows[y * stride..(y + 1) * stride];
        if current != expected {
            return Err(Jbig2Error::VerificationFailed);
        }
    }

    if coder.stuffed() > MAX_FLUSH_STUFFED_BYTES {
        return Err(Jbig2Error::Truncated);
    }
    Ok(())
}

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

struct MmrBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> MmrBitReader<'a> {
    #[inline]
    fn new(data: &'a [u8]) -> Self {
        let mut reader = Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        };
        reader.refill();
        reader
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.bits <= 32 && self.pos + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[self.pos],
                self.data[self.pos + 1],
                self.data[self.pos + 2],
                self.data[self.pos + 3],
            ]);
            self.buf |= u64::from(word) << (32 - self.bits);
            self.bits += 32;
            self.pos += 4;
            return;
        }
        while self.bits <= 56 && self.pos < self.data.len() {
            self.buf |= u64::from(self.data[self.pos]) << (56 - self.bits);
            self.bits += 8;
            self.pos += 1;
        }
    }

    #[inline(always)]
    fn consume(&mut self, n: u32) {
        self.buf <<= n;
        self.bits = self.bits.wrapping_sub(n);
    }

    #[inline(always)]
    fn decode_white_run(&mut self) -> Option<u32> {
        let mut total = 0u32;
        loop {
            if self.bits < 16 {
                self.refill();
            }
            let mut entry = WHITE_TABLES.primary[(self.buf >> 55) as usize];
            let mut len = u32::from(entry & 0x0f);
            if len == 0x0f {
                let base = usize::from(entry >> 4);
                entry = WHITE_TABLES.ext[base + (((self.buf >> 52) & 0x07) as usize)];
                len = u32::from(entry & 0x0f);
            }
            if len == 0 || self.bits < len {
                return None;
            }
            self.consume(len);
            let run = u32::from(entry >> 4);
            total = total.checked_add(run)?;
            if run < 64 {
                return Some(total);
            }
        }
    }

    #[inline(always)]
    fn decode_black_run(&mut self) -> Option<u32> {
        let mut total = 0u32;
        loop {
            if self.bits < 16 {
                self.refill();
            }
            let mut entry = BLACK_TABLES.primary[(self.buf >> 55) as usize];
            let mut len = u32::from(entry & 0x0f);
            if len == 0x0f {
                let base = usize::from(entry >> 4);
                entry = BLACK_TABLES.ext[base + (((self.buf >> 51) & 0x0f) as usize)];
                len = u32::from(entry & 0x0f);
            }
            if len == 0 || self.bits < len {
                return None;
            }
            self.consume(len);
            let run = u32::from(entry >> 4);
            total = total.checked_add(run)?;
            if run < 64 {
                return Some(total);
            }
        }
    }
}

pub(crate) fn decode_mmr(
    width: u32,
    height: u32,
    stride: usize,
    data: &[u8],
) -> Result<OwnedBilevel, Jbig2Error> {
    let fax_width = u16::try_from(width)
        .map(u32::from)
        .map_err(|_| Jbig2Error::Unsupported("MMR bitmap width exceeds the decoder limit"))?;
    let _fax_height = u16::try_from(height)
        .map_err(|_| Jbig2Error::Unsupported("MMR bitmap height exceeds the decoder limit"))?;
    let width_i32 = fax_width as i32;
    let mut rows = allocate_zeroed(stride, height)?;
    let mut reader = MmrBitReader::new(data);
    let mut reference = Vec::<i32>::with_capacity((width as usize / 4).max(64) + 3);
    reference.extend_from_slice(&[width_i32, width_i32, width_i32]);
    let mut ref_len = 0usize;
    let mut ref_strict = true;
    let mut current = Vec::<i32>::with_capacity((width as usize / 4).max(64) + 3);

    for y in 0..height as usize {
        current.clear();
        let mut p = 0usize;
        let mut a0 = -1i32;
        let mut black = false;
        let mut eof = false;
        let mut cur_strict = true;
        let mut last_pushed = -1i32;

        loop {
            if reader.bits < 16 {
                reader.refill();
            }
            if (reader.buf as i64) < 0 {
                if reader.bits < 1 {
                    return Err(Jbig2Error::InvalidMmrData);
                }
                while reference[p] <= a0 {
                    p += 2;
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
                    p += ones;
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
                p += 1;
                black = !black;
                continue;
            }

            let top7 = (reader.buf >> 57) as usize;
            if top7 == 0 {
                if reader.bits >= 12 && (reader.buf >> 52) == 1 {
                    reader.consume(12);
                    eof = true;
                    break;
                }
                return Err(Jbig2Error::InvalidMmrData);
            }

            let packed = MODE_LUT[top7];
            let kind = packed >> 4;
            let len = u32::from(packed & 0x0f);
            if kind == MODE_INVALID || reader.bits < len {
                return Err(Jbig2Error::InvalidMmrData);
            }
            reader.consume(len);

            match kind {
                MODE_PASS => {
                    while reference[p] <= a0 {
                        p += 2;
                    }
                    if p >= ref_len {
                        if a0 < 0 {
                            a0 = 0;
                        } else {
                            return Err(Jbig2Error::InvalidMmrData);
                        }
                    } else if p + 1 < ref_len {
                        a0 = reference[p + 1];
                        p += 2;
                    } else {
                        if a0 < 0 {
                            a0 = 0;
                        }
                        p += 2;
                        if p > ref_len + 1 {
                            p = ref_len + usize::from(((ref_len & 1) == 0) == black);
                        }
                    }
                }
                MODE_HORIZ => {
                    let start = a0.max(0) as u32;
                    let a0a1 = if black {
                        reader.decode_black_run()
                    } else {
                        reader.decode_white_run()
                    }
                    .ok_or(Jbig2Error::InvalidMmrData)?;
                    let a1a2 = if black {
                        reader.decode_white_run()
                    } else {
                        reader.decode_black_run()
                    }
                    .ok_or(Jbig2Error::InvalidMmrData)?;
                    let a1 = start.checked_add(a0a1).ok_or(Jbig2Error::InvalidMmrData)?;
                    let a2 = a1.checked_add(a1a2).ok_or(Jbig2Error::InvalidMmrData)?;
                    if a1 < fax_width {
                        let a1_i = a1 as i32;
                        cur_strict &= a1_i > last_pushed;
                        last_pushed = a1_i;
                        current.push(a1_i);
                    }
                    if a2 >= fax_width {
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
                        p += 2;
                    }
                    let a1 = reference[p] + delta;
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
                        p += 1;
                    } else if p == 0 {
                        p = 1;
                    } else {
                        p -= 1;
                        while p >= 2 && reference[p - 2] > a0 {
                            p -= 2;
                        }
                    }
                }
                MODE_EXT => return Err(Jbig2Error::InvalidMmrData),
                _ => return Err(Jbig2Error::InvalidMmrData),
            }
            if a0 >= width_i32 {
                break;
            }
        }

        if eof {
            break;
        }
        let row = &mut rows[y * stride..(y + 1) * stride];
        let width_usize = width as usize;
        for run in current.chunks(2) {
            let start = (run[0] as usize).min(width_usize);
            let end = run
                .get(1)
                .map_or(width_usize, |&e| (e as usize).min(width_usize));
            if start < end {
                fill_bit_span(row, start, end);
            }
        }
        ref_len = current.len();
        ref_strict = cur_strict;
        current.extend_from_slice(&[width_i32, width_i32, width_i32]);
        std::mem::swap(&mut reference, &mut current);
    }

    Ok(OwnedBilevel {
        width,
        height,
        rows,
    })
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

fn allocate_zeroed(stride: usize, height: u32) -> Result<Vec<u8>, Jbig2Error> {
    let length = stride
        .checked_mul(height as usize)
        .ok_or(Jbig2Error::AllocationFailed)?;
    let mut rows = Vec::new();
    rows.try_reserve_exact(length)
        .map_err(|_| Jbig2Error::AllocationFailed)?;
    rows.resize(length, 0);
    Ok(rows)
}

#[inline]
fn initial_context(above0: &[u8], above1: &[u8]) -> u16 {
    (u16::from(above0[0] >> 5) << 11) | (u16::from(above1[0] >> 4) << 4)
}
