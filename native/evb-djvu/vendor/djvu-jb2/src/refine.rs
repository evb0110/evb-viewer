//! Refinement bitmap decoding with the 11-bit context.

use super::*;

// ────────────────────────────────────────────────────────────────────────────
// Refinement bitmap decode: 11-bit context
// ────────────────────────────────────────────────────────────────────────────

/// Decode a bitmap using the refinement (11-pixel context) method.
///
/// The new (child) bitmap `cbm` is decoded relative to a reference (matched)
/// bitmap `mbm`. Center alignment is used per the DjVu spec.
pub(super) fn decode_bitmap_ref(
    zp: &mut ZpDecoder<'_>,
    ctx: &mut [u32; 2048],
    width: i32,
    height: i32,
    mbm: &Jbm,
    pool: &mut Vec<u8>,
    scratch: &mut RowScratch,
) -> Result<Jbm, Jb2Error> {
    let pixels = (width.max(0) as usize).saturating_mul(height.max(0) as usize);
    if pixels > MAX_SYMBOL_PIXELS {
        return Err(Jb2Error::ImageTooLarge);
    }
    if width <= 0 || height <= 0 {
        return Ok(Jbm::new_from_pool(width, height, pool));
    }
    let mut cbm = Jbm::new_from_pool(width, height, pool);

    // Center alignment: anchor the reference bitmap at the center of the child.
    let crow = (height - 1) >> 1;
    let ccol = (width - 1) >> 1;
    let mrow = (mbm.height - 1) >> 1;
    let mcol = (mbm.width - 1) >> 1;
    let row_shift = mrow - crow;
    let col_shift = mcol - ccol;

    let cw = width as usize;
    let cstride = cbm.stride();
    let padded_w = cw + 5;
    let mw = mbm.width.max(0) as usize;
    let mstride = mbm.stride();

    // Zero-padded scratch rows aligned to child columns:
    // index `col + 2` corresponds to child column `col` (and mbm column `col + col_shift`).
    // Layout: [0, 0, cols(0..cw), 0, 0, 0].
    scratch.ensure_ref(padded_w);
    let s_cbm_curr = &mut scratch.r0;
    let s_cbm_prev1 = &mut scratch.r1;
    let s_mbm_r2 = &mut scratch.r2;
    let s_mbm_r1 = &mut scratch.r3;
    let s_mbm_r0 = &mut scratch.r4;
    let mbm_tmp = &mut scratch.tmp;

    s_cbm_prev1[..padded_w].fill(0);
    s_cbm_curr[0] = 0;
    s_cbm_curr[1] = 0;
    s_cbm_curr[cw + 2] = 0;
    s_cbm_curr[cw + 3] = 0;
    s_cbm_curr[cw + 4] = 0;

    let unpack_mbm_row = |r: i32, dst: &mut [u8], tmp: &mut Vec<u8>| {
        let dst = &mut dst[..padded_w];
        if r < 0 || r >= mbm.height || mw == 0 {
            dst.fill(0);
            return;
        }
        let off = r as usize * mstride;
        let src_row = &mbm.data[off..off + mstride];
        // Map mbm pixel `mc` -> child-aligned index `mc - col_shift + 2`.
        let dst_origin = 2isize - col_shift as isize;
        if dst_origin >= 0 && (dst_origin as usize) + mw <= padded_w {
            let start = dst_origin as usize;
            dst[..start].fill(0);
            unpack_row_into(src_row, mw, &mut dst[start..start + mw]);
            dst[start + mw..].fill(0);
        } else {
            // Rare fallback when reference symbol is significantly wider than child.
            if tmp.len() < mw {
                tmp.resize(mw, 0);
            }
            unpack_row_into(src_row, mw, &mut tmp[..mw]);
            dst.fill(0);
            let mc_start = (col_shift as isize - 2).clamp(0, mw as isize) as usize;
            let mc_end = (col_shift as isize + padded_w as isize - 2)
                .clamp(mc_start as isize, mw as isize) as usize;
            if mc_start < mc_end {
                let dst_start = (mc_start as isize + dst_origin) as usize;
                let len = mc_end - mc_start;
                dst[dst_start..dst_start + len].copy_from_slice(&tmp[mc_start..mc_end]);
            }
        }
    };

    // Prime the rolling mbm scratch before the first iteration (row = height-1):
    // mbm_r2 = mbm[mr+1], mbm_r1 = mbm[mr], mbm_r0 = mbm[mr-1], with mr = (height-1) + row_shift.
    let first_mr = (height - 1) + row_shift;
    unpack_mbm_row(first_mr + 1, s_mbm_r2, mbm_tmp);
    unpack_mbm_row(first_mr, s_mbm_r1, mbm_tmp);
    unpack_mbm_row(first_mr - 1, s_mbm_r0, mbm_tmp);

    // Only `a` and `fence` are touched on the hot `z <= fence` fast path.
    let mut a: u32 = zp.a;
    let mut fence: u32 = zp.fence;

    for row in (0..height).rev() {
        let mut prev_bit = false;
        let mut c_r1 = ((s_cbm_prev1[2] as usize) << 1) | (s_cbm_prev1[3] as usize);
        let mut m_r1 =
            ((s_mbm_r1[1] as usize) << 2) | ((s_mbm_r1[2] as usize) << 1) | (s_mbm_r1[3] as usize);
        let mut m_r0 =
            ((s_mbm_r0[1] as usize) << 2) | ((s_mbm_r0[2] as usize) << 1) | (s_mbm_r0[3] as usize);

        let curr_s = &mut s_cbm_curr[2..2 + cw];
        let c1_s = &s_cbm_prev1[4..4 + cw];
        let m2_s = &s_mbm_r2[2..2 + cw];
        let m1_s = &s_mbm_r1[4..4 + cw];
        let m0_s = &s_mbm_r0[4..4 + cw];

        let mut x = 0usize;
        while x < cw {
            if (c_r1 | m_r1 | m_r0) == 0 && !prev_bit {
                let e0 = ctx[0];
                if (e0 & 1) == 0 {
                    let p0 = e0 >> 8;
                    let step8 = p0 << 3;
                    while x + 8 <= cw && a + step8 <= fence {
                        let w = u64::from_ne_bytes(m2_s[x..x + 8].try_into().unwrap())
                            | u64::from_ne_bytes(c1_s[x..x + 8].try_into().unwrap())
                            | u64::from_ne_bytes(m1_s[x..x + 8].try_into().unwrap())
                            | u64::from_ne_bytes(m0_s[x..x + 8].try_into().unwrap());
                        if w != 0 {
                            break;
                        }
                        curr_s[x..x + 8].copy_from_slice(&[0u8; 8]);
                        a += step8;
                        x += 8;
                    }
                    let step4 = p0 << 2;
                    while x + 4 <= cw && a + step4 <= fence {
                        let w = u32::from_ne_bytes(m2_s[x..x + 4].try_into().unwrap())
                            | u32::from_ne_bytes(c1_s[x..x + 4].try_into().unwrap())
                            | u32::from_ne_bytes(m1_s[x..x + 4].try_into().unwrap())
                            | u32::from_ne_bytes(m0_s[x..x + 4].try_into().unwrap());
                        if w != 0 {
                            break;
                        }
                        curr_s[x..x + 4].copy_from_slice(&[0u8; 4]);
                        a += step4;
                        x += 4;
                    }
                    if x >= cw {
                        break;
                    }
                }
            } else if c_r1 == 0b111 && prev_bit && m_r1 == 0b111 && m_r0 == 0b111 {
                let e1 = ctx[2047];
                if (e1 & 1) != 0 {
                    let step4 = (e1 >> 8) << 2;
                    while x + 4 <= cw && a + step4 <= fence {
                        let w = u32::from_ne_bytes(m2_s[x..x + 4].try_into().unwrap())
                            & u32::from_ne_bytes(c1_s[x..x + 4].try_into().unwrap())
                            & u32::from_ne_bytes(m1_s[x..x + 4].try_into().unwrap())
                            & u32::from_ne_bytes(m0_s[x..x + 4].try_into().unwrap());
                        if w != 0x0101_0101 {
                            break;
                        }
                        curr_s[x..x + 4].copy_from_slice(&[1u8; 4]);
                        a += step4;
                        x += 4;
                    }
                    if x >= cw {
                        break;
                    }
                }
            }

            // `base` has zero dependency on any pixel in the current row (`prev_bit`
            // is bit 7). Loading both `ctx[base]` and `ctx[base | 128]` hides L1d
            // load latency off the loop-carried critical path behind a 1-cycle select.
            let m_r2 = m2_s[x] as usize;
            let base = ((c_r1 << 8) | (m_r2 << 6) | (m_r1 << 3) | m_r0) & (2047 & !128);
            let pair = (ctx[base] as u64) | ((ctx[base | 128] as u64) << 32);
            let entry = (pair >> ((prev_bit as u32) << 5)) as u32;
            let z = a + (entry >> 8);
            let bit = if z <= fence {
                a = z;
                (entry & 1) != 0
            } else {
                let cidx = base | ((prev_bit as usize) << 7);
                let packed = decode_slow_packed(zp, a, &mut ctx[cidx], z);
                a = ((packed >> 16) & 0xffff) as u32;
                fence = (packed >> 32) as u32;
                (packed & 1) != 0
            };

            curr_s[x] = bit as u8;
            c_r1 = ((c_r1 << 1) & 0b111) | (c1_s[x] as usize);
            prev_bit = bit;
            m_r1 = ((m_r1 << 1) & 0b111) | (m1_s[x] as usize);
            m_r0 = ((m_r0 << 1) & 0b111) | (m0_s[x] as usize);
            x += 1;
        }

        // Pack current cbm row into storage.
        pack_row_into(
            &s_cbm_curr[2..2 + cw],
            cw,
            &mut cbm.data[row as usize * cstride..(row as usize + 1) * cstride],
        );

        // Rotate cbm scratch: prev1 <- curr, curr <- old prev1 (reused next iteration).
        core::mem::swap(s_cbm_prev1, s_cbm_curr);

        // Rotate mbm scratch: r2 <- r1, r1 <- r0, r0 <- freshly unpacked mr-2.
        core::mem::swap(s_mbm_r2, s_mbm_r1);
        core::mem::swap(s_mbm_r1, s_mbm_r0);
        if row > 0 {
            unpack_mbm_row((row + row_shift) - 2, s_mbm_r0, mbm_tmp);
        }
    }

    zp.a = a;
    zp.fence = fence;

    Ok(cbm)
}
