//! Blitting symbols directly onto top-down packed `Bitmap`s (and blit maps).

use super::*;

// ────────────────────────────────────────────────────────────────────────────
// Blit symbol directly into a top-down packed Bitmap + top-down blit_map
// ────────────────────────────────────────────────────────────────────────────

/// Blit a symbol directly into a top-down packed `Bitmap` and top-down
/// `blit_map` with JB2 bottom-left -> top-down coordinate flip.
pub(super) fn blit_indexed(
    bm: &mut Bitmap,
    blit_map: &mut [i32],
    symbol: &Jbm,
    x: i32,
    y: i32,
    blit_idx: i32,
) {
    // Guard: negative/zero dimensions would wrap `width as usize` to a huge value
    // in the fast-path loop, causing an effectively infinite iteration count.
    if symbol.width <= 0 || symbol.height <= 0 {
        return;
    }
    blit_to_bitmap(bm, symbol, x, y);

    let bw = bm.width as i64;
    let bh = bm.height as i64;
    let pw = bm.width as usize;
    let sw = symbol.width as i64;
    let sh = symbol.height as i64;
    let sym_stride = symbol.stride();

    let row_start = (-(y as i64)).clamp(0, sh) as usize;
    let row_end = (bh - y as i64).clamp(row_start as i64, sh) as usize;
    let col_start = (-(x as i64)).clamp(0, sw) as usize;
    let col_end = (bw - x as i64).clamp(col_start as i64, sw) as usize;
    if row_start >= row_end || col_start >= col_end {
        return;
    }

    if col_start == 0 && col_end == sw as usize {
        let x_u = x as usize;
        for sym_row in row_start..row_end {
            let y_top = (bh - 1 - y as i64 - sym_row as i64) as usize;
            let dst_row = &mut blit_map[y_top * pw + x_u..y_top * pw + x_u + sw as usize];
            let src_row = &symbol.data[sym_row * sym_stride..sym_row * sym_stride + sym_stride];
            for (byte_i, &b) in src_row.iter().enumerate() {
                let mut bits = b;
                if bits == 0 {
                    continue;
                }
                let base = byte_i * 8;
                while bits != 0 {
                    let bit_pos = bits.leading_zeros() as usize;
                    dst_row[base + bit_pos] = blit_idx;
                    bits &= !(0x80u8 >> bit_pos);
                }
            }
        }
    } else {
        let byte_start = col_start / 8;
        let byte_end = col_end.div_ceil(8);
        let first_mask = 0xffu8 >> (col_start & 7);
        let last_rem = col_end & 7;
        let last_mask = if last_rem == 0 {
            0xffu8
        } else {
            0xffu8 << (8 - last_rem)
        };
        for sym_row in row_start..row_end {
            let y_top = (bh - 1 - y as i64 - sym_row as i64) as usize;
            let row_base = y_top * pw;
            let src_row = &symbol.data[sym_row * sym_stride..sym_row * sym_stride + sym_stride];
            for (byte_i, &raw) in src_row.iter().enumerate().take(byte_end).skip(byte_start) {
                let mut bits = raw;
                if byte_i == byte_start {
                    bits &= first_mask;
                }
                if byte_i + 1 == byte_end {
                    bits &= last_mask;
                }
                if bits == 0 {
                    continue;
                }
                let base_x = (x as i64 + (byte_i * 8) as i64) as isize;
                while bits != 0 {
                    let bit_pos = bits.leading_zeros() as usize;
                    let px = (base_x + bit_pos as isize) as usize;
                    blit_map[row_base + px] = blit_idx;
                    bits &= !(0x80u8 >> bit_pos);
                }
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Blit symbol directly into a packed Bitmap (no intermediate byte-per-pixel buffer)
// ────────────────────────────────────────────────────────────────────────────

/// Blit a symbol into a packed Bitmap with JB2→bitmap coordinate flip.
///
/// JB2 uses y=0 at the bottom; `Bitmap` uses y=0 at the top.
/// Both source (`Jbm`) and destination (`Bitmap`) are 1-bit-per-pixel,
/// MSB-first within byte, byte-aligned rows. Fast path is a shift-align
/// byte/word OR; no bit packing needed.
pub(super) fn blit_to_bitmap(bm: &mut Bitmap, sym: &Jbm, x: i32, y: i32) {
    if sym.width <= 0 || sym.height <= 0 {
        return;
    }
    let bw = bm.width as i32;
    let bh = bm.height as i32;
    let bm_stride = bm.row_stride();
    let sw = sym.width;
    let sh = sym.height;
    let sym_stride = sym.stride();

    // Fast path: symbol completely within bitmap bounds.
    if x >= 0
        && y >= 0
        && x.checked_add(sw).is_some_and(|v| v <= bw)
        && y.checked_add(sh).is_some_and(|v| v <= bh)
    {
        let x_off = x as usize;
        let byte_off = x_off / 8;
        let bit_off = x_off & 7;
        let sw_u = sw as usize;
        let bm_y_base = (bm.height as usize) - 1 - y as usize;

        if bit_off == 0 {
            for sym_row in 0..sh as usize {
                let bm_y = bm_y_base - sym_row;
                let src = &sym.data[sym_row * sym_stride..sym_row * sym_stride + sym_stride];
                let dst = &mut bm.data
                    [bm_y * bm_stride + byte_off..bm_y * bm_stride + byte_off + sym_stride];
                let mut i = 0usize;
                while i + 8 <= sym_stride {
                    let d = u64::from_ne_bytes(dst[i..i + 8].try_into().unwrap());
                    let s = u64::from_ne_bytes(src[i..i + 8].try_into().unwrap());
                    dst[i..i + 8].copy_from_slice(&(d | s).to_ne_bytes());
                    i += 8;
                }
                while i < sym_stride {
                    dst[i] |= src[i];
                    i += 1;
                }
            }
        } else {
            let rshift = bit_off as u32;
            let lshift = 8 - rshift;
            let dst_bytes = (bit_off + sw_u).div_ceil(8);
            for sym_row in 0..sh as usize {
                let bm_y = bm_y_base - sym_row;
                let src = &sym.data[sym_row * sym_stride..sym_row * sym_stride + sym_stride];
                let dst = &mut bm.data
                    [bm_y * bm_stride + byte_off..bm_y * bm_stride + byte_off + dst_bytes];
                let mut prev = 0u8;
                let mut i = 0usize;
                while i + 8 <= sym_stride {
                    let s = u64::from_be_bytes(src[i..i + 8].try_into().unwrap());
                    let shifted = ((prev as u64) << (56 + lshift)) | (s >> rshift);
                    let d = u64::from_be_bytes(dst[i..i + 8].try_into().unwrap());
                    dst[i..i + 8].copy_from_slice(&(d | shifted).to_be_bytes());
                    prev = src[i + 7];
                    i += 8;
                }
                while i < sym_stride {
                    let s = src[i];
                    dst[i] |= (prev << lshift) | (s >> rshift);
                    prev = s;
                    i += 1;
                }
                if dst_bytes > sym_stride {
                    dst[sym_stride] |= prev << lshift;
                }
            }
        }
    } else {
        // Clipped path: compute visible row/col ranges once and OR at byte granularity.
        let bw64 = bm.width as i64;
        let bh64 = bm.height as i64;
        let sw64 = sw as i64;
        let sh64 = sh as i64;

        let row_start = (-(y as i64)).clamp(0, sh64) as usize;
        let row_end = (bh64 - y as i64).clamp(row_start as i64, sh64) as usize;
        let col_start = (-(x as i64)).clamp(0, sw64) as usize;
        let col_end = (bw64 - x as i64).clamp(col_start as i64, sw64) as usize;
        if row_start >= row_end || col_start >= col_end {
            return;
        }

        let copy_w = col_end - col_start;
        let dst_x = (x as i64 + col_start as i64) as usize;
        let src_byte_start = col_start / 8;
        let src_bit_off = col_start & 7;
        let dst_byte_start = dst_x / 8;
        let dst_bit_off = dst_x & 7;
        let n_src_out = copy_w.div_ceil(8);
        let dst_bytes = (dst_bit_off + copy_w).div_ceil(8);
        let last_rem = copy_w & 7;
        let last_mask = if last_rem == 0 {
            0xffu8
        } else {
            0xffu8 << (8 - last_rem)
        };

        for sym_row in row_start..row_end {
            let bm_y = (bh64 - 1 - y as i64 - sym_row as i64) as usize;
            let src_row = &sym.data[sym_row * sym_stride..sym_row * sym_stride + sym_stride];
            let dst_row = &mut bm.data
                [bm_y * bm_stride + dst_byte_start..bm_y * bm_stride + dst_byte_start + dst_bytes];

            if dst_bit_off == 0 {
                for (i, d) in dst_row.iter_mut().enumerate().take(n_src_out) {
                    let mut b = if src_bit_off == 0 {
                        src_row[src_byte_start + i]
                    } else {
                        let hi = src_row[src_byte_start + i] << src_bit_off;
                        let lo = if src_byte_start + i + 1 < sym_stride {
                            src_row[src_byte_start + i + 1] >> (8 - src_bit_off)
                        } else {
                            0
                        };
                        hi | lo
                    };
                    if i + 1 == n_src_out {
                        b &= last_mask;
                    }
                    *d |= b;
                }
            } else {
                let rshift = dst_bit_off as u32;
                let lshift = 8 - rshift;
                let mut prev = 0u8;
                for i in 0..n_src_out {
                    let mut b = if src_bit_off == 0 {
                        src_row[src_byte_start + i]
                    } else {
                        let hi = src_row[src_byte_start + i] << src_bit_off;
                        let lo = if src_byte_start + i + 1 < sym_stride {
                            src_row[src_byte_start + i + 1] >> (8 - src_bit_off)
                        } else {
                            0
                        };
                        hi | lo
                    };
                    if i + 1 == n_src_out {
                        b &= last_mask;
                    }
                    dst_row[i] |= (prev << lshift) | (b >> rshift);
                    prev = b;
                }
                if dst_bytes > n_src_out {
                    dst_row[n_src_out] |= prev << lshift;
                }
            }
        }
    }
}

/// Blit a symbol into a `1/2^shift`-resolution packed Bitmap, OR-reducing
/// (max-pooling) each set source pixel into its downsampled destination cell.
///
/// Mirrors [`blit_to_bitmap`]'s coordinate flip (JB2 y=0 at the bottom,
/// `Bitmap` y=0 at the top) but works in the full-resolution coordinate space
/// per source pixel — `full_w`/`full_h` are the *undownsampled* page
/// dimensions — then right-shifts by `shift` to land in the smaller `bm`.
pub(super) fn blit_to_bitmap_downsampled(
    bm: &mut Bitmap,
    sym: &Jbm,
    x: i32,
    y: i32,
    full_w: i32,
    full_h: i32,
    shift: u32,
) {
    if sym.width <= 0 || sym.height <= 0 {
        return;
    }
    let dst_w = bm.width as usize;
    let dst_h = bm.height as usize;
    let bm_stride = bm.row_stride();
    let sw = sym.width as i64;
    let sh = sym.height as i64;
    let sym_stride = sym.stride();
    let fw = full_w as i64;
    let fh = full_h as i64;

    let row_start = (-(y as i64)).clamp(0, sh) as usize;
    let row_end = (fh - y as i64).clamp(row_start as i64, sh) as usize;
    let col_start = (-(x as i64)).clamp(0, sw) as usize;
    let col_end = (fw - x as i64).clamp(col_start as i64, sw) as usize;
    if row_start >= row_end || col_start >= col_end {
        return;
    }

    let byte_start = col_start / 8;
    let byte_end = col_end.div_ceil(8);
    let first_mask = 0xffu8 >> (col_start & 7);
    let last_rem = col_end & 7;
    let last_mask = if last_rem == 0 {
        0xffu8
    } else {
        0xffu8 << (8 - last_rem)
    };

    for sym_row in row_start..row_end {
        // JB2 row 0 = bottom of the page; `Bitmap` row 0 = top, matching
        // `blit_to_bitmap`'s `bm.height - 1 - y` flip before downsampling.
        let full_y_top = (fh - 1 - y as i64 - sym_row as i64) as usize;
        let dy = full_y_top >> shift;
        if dy >= dst_h {
            continue;
        }
        let row_off = dy * bm_stride;
        let src_row = &sym.data[sym_row * sym_stride..sym_row * sym_stride + sym_stride];
        for (byte_i, &raw) in src_row.iter().enumerate().take(byte_end).skip(byte_start) {
            let mut bits = raw;
            if bits == 0 {
                continue;
            }
            if byte_i == byte_start {
                bits &= first_mask;
            }
            if byte_i + 1 == byte_end {
                bits &= last_mask;
            }
            if bits == 0 {
                continue;
            }
            let base_x = (x as i64 + (byte_i * 8) as i64) as isize;
            while bits != 0 {
                let bit_pos = bits.leading_zeros() as usize;
                let full_x = (base_x + bit_pos as isize) as usize;
                let dx = full_x >> shift;
                if dx < dst_w {
                    bm.data[row_off + (dx >> 3)] |= 0x80u8 >> (dx & 7);
                }
                bits &= !(0x80u8 >> bit_pos);
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// SWAR 8-byte-to-1-byte bit packer
// ────────────────────────────────────────────────────────────────────────────

/// Pack 8 input bytes (each strictly 0 or 1) into one MSB-first output byte:
/// bit 7 = `s[0]`, bit 6 = `s[1]`, ..., bit 0 = `s[7]`.
///
/// Uses a 3-op SWAR multiply-shift (`u64::from_le_bytes` avoids byte-swap on
/// little-endian targets while staying endian-independent).
#[inline(always)]
pub(super) fn pack_byte(s: &[u8; 8]) -> u8 {
    debug_assert!(s.iter().all(|&b| b <= 1));
    (u64::from_le_bytes(*s).wrapping_mul(0x8040_2010_0804_0201) >> 56) as u8
}
