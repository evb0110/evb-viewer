use std::convert::Infallible;

use crate::{
    arith::{Decoder, Encoder},
    mmr, Jbig2Error, OwnedBilevel,
};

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
        let (r0, rest) = ring.split_at_mut(1);
        let (r1, r2) = rest.split_at_mut(1);
        let (current, above0, above1): (&mut [u8], &[u8], &[u8]) = match cur_slot {
            0 => (&mut r0[0], &r1[0], &r2[0]),
            1 => (&mut r1[0], &r2[0], &r0[0]),
            _ => (&mut r2[0], &r0[0], &r1[0]),
        };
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
    let mut rows = allocate_zeroed(stride, height)?;
    let width_usize = width as usize;
    mmr::decode_rows_slice(data, 0, fax_width, height as usize, |y, changes| {
        let row = &mut rows[y * stride..(y + 1) * stride];
        mmr::fill_black_runs_i32(row, changes, width_usize);
        Ok::<(), Infallible>(())
    })
    .map_err(|_| Jbig2Error::InvalidMmrData)?;

    Ok(OwnedBilevel {
        width,
        height,
        rows,
    })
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
