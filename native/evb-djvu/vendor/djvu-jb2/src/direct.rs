//! Direct bitmap decoding with the 10-bit context, and the decoder budgets.

use super::*;

// ────────────────────────────────────────────────────────────────────────────
// Direct bitmap decode: 10-bit context
// ────────────────────────────────────────────────────────────────────────────

/// Decode a bitmap using the direct (10-pixel context) method.
///
/// Decodes top-to-bottom using an incremental rolling window that avoids
/// recomputing all 10 context bits from scratch each pixel.
pub(super) const MAX_SYMBOL_PIXELS: usize = 16 * 1024 * 1024; // 16 MP per symbol — allows large connected components while bounding DoS input
// Post-EOF spin guard. The ZP coder buffers up to 32 bits (4 bytes) of
// look-ahead, so its byte buffer drains a few bytes *before* the logical end of
// a valid stream: `zp.is_exhausted()` (pos ≥ len) flips while the final symbol
// still decodes legitimately from buffered bits, and no synthetic padding has
// been read yet. `synthetic_bytes()` counts only genuine post-EOF `0xFF` fill,
// so it stays 0 through a valid tail and climbs without bound once the stream
// is exhausted and spinning. Allowing this many synthetic bytes covers the
// look-ahead flush (≈4–8 bytes) with margin; beyond it every remaining bit is
// fill, so we stop. A single oversized symbol decoded within the slack window
// is still capped by `check_pixel_budget` (16 MP/symbol, 256 MP total).
//
// Using `zp.is_exhausted()` here instead wrongly rejects valid pages whose last
// symbol is larger than a few KB and finishes right at EOF (reported 2026-06).
pub(super) const ZP_EOF_SLACK_BYTES: usize = 16;
// 256 MP cumulative decoded-symbol work. Dense JB2 pages can contain many
// direct or refinement records whose individual symbols are valid and whose
// blit work is bounded separately below; 64 MP was too low for the
// `pathogenic_bacteria_1896.djvu` corpus (#258).
pub(crate) const MAX_TOTAL_SYMBOL_PIXELS: usize = 256 * 1024 * 1024;
// Per-PAGE cumulative decoded-symbol work (Sjbz). A page mask is at most a few MP
// of foreground; even dense pages with refinement records stay well under this.
// The 256 MP ceiling above is needed for the cross-page *shared dictionary* (Djbz,
// #258) but is far too loose for a single page: a crafted sub-1 KB Sjbz of matched-
// refinement records can otherwise decode ~48 MP (≈0.6 s native, a libFuzzer
// timeout under ASAN). Bounding per-page symbol work stops that amplification while
// leaving the dictionary path on the higher ceiling.
//
// 16 MP, not 32: the corpus's densest page needs >8 MP but <16 MP, and at 32 MP the
// fuzz_jb2 regression seed still decoded ~6 s under ASAN — close enough to the 10 s
// libFuzzer per-input timeout to flake intermittently on slow CI runners. 16 MP
// halves that worst case (~3-5 s) for a comfortable margin while still accepting
// every real page.
//
// The budget is counted in work units, not pixels. A refinement pixel (records
// 4–6) costs `REFINE_PIXEL_WORK` units and a direct pixel (records 1–3, 8) one
// unit: on low-entropy input, where ZP decodes from buffered bits without
// renormalizing, refinement decodes at ≈ 15 ns/px and direct at ≈ 4 ns/px
// (native). So 16 MP of refinement — the fuzz worst case above — and 64 MP of
// direct records cost about the same time. The direct allowance lets a page up
// to the 64 MP page limit be coded as direct tiles: a 62 MP scan otherwise failed
// with `ImageTooLarge`. Any stream that passed the old 16 MP pixel cap still passes.
//
// Native builds take pages up to 160 MP (600 DPI A3 is 70 MP). The direct
// allowance grows with the page limit, and refinement with the page itself, see
// `page_symbol_budget`. wasm32 keeps the 64 MP limits.
pub(crate) const MAX_PAGE_PIXELS: usize = if cfg!(target_arch = "wasm32") {
    64 * 1024 * 1024
} else {
    160_000_000
};
pub(crate) const MAX_PAGE_SYMBOL_WORK: usize = if cfg!(target_arch = "wasm32") {
    64 * 1024 * 1024
} else {
    160 * 1024 * 1024
};
/// Work units per decoded refinement pixel; see [`MAX_PAGE_SYMBOL_WORK`].
pub(crate) const REFINE_PIXEL_WORK: usize = if cfg!(target_arch = "wasm32") { 4 } else { 10 };
pub(super) const MAX_TOTAL_BLIT_PIXELS: usize = 256 * 1024 * 1024; // 256 MP total blit work — prevents type-7 DoS
pub(super) const MAX_RECORDS: usize = 65_536; // 64 K records per stream — prevents DoS via record-loop spin on exhausted ZP input

/// Record limit of one shared dictionary stream. A comment octet costs one record.
///
/// A dictionary holds one record per symbol, and a long bundle can share more
/// than 64 K of them. The stream has no page size to scale by and equal small
/// symbols shrink to a few bytes, so the limit is fixed.
pub(super) const MAX_DICT_RECORDS: usize = 1 << 20;

/// Record budget of one page stream. A comment octet costs one record.
///
/// ZP decodes a skewed record type from a fraction of a bit, so a stream of
/// about 100 bytes can encode millions of records before its input runs out.
/// A valid page needs about one record per connected component. Dense 400 DPI
/// halftone pages exceed 64 K, and every component needs at least a 2 × 2 cell.
/// Allow one record per such cell beyond the fixed allowance. A 64 MP page of
/// single-pixel copies, the slowest records no other budget limits, fills it
/// in about 2 s natively. The size comes from the stream header, so larger
/// pages get no more records than that.
pub(super) fn page_record_budget(page_pixels: usize) -> usize {
    MAX_RECORDS + page_pixels.min(64 * 1024 * 1024) / 4
}

/// Work units one page stream may spend on decoding symbols.
///
/// Every page gets [`MAX_PAGE_SYMBOL_WORK`], of which refinement can use 16 MP.
/// An encoder that matches shapes refines most of the ink of a text page, and the
/// boxes around that ink approach the page area, so a larger native page may
/// refine every one of its pixels once. The size comes from the stream header; a
/// stream that ends early still stops at [`ZP_EOF_SLACK_BYTES`]. wasm32 keeps the
/// fixed limit.
pub(super) fn page_symbol_budget(page_pixels: usize) -> usize {
    if cfg!(target_arch = "wasm32") {
        MAX_PAGE_SYMBOL_WORK
    } else {
        MAX_PAGE_SYMBOL_WORK.max(page_pixels.saturating_mul(REFINE_PIXEL_WORK))
    }
}

/// Check that decoding a `w × h` symbol won't exceed per-symbol or stream-total budgets.
///
/// The stream total grows by `pixels × work` (`work` = 1 for direct records,
/// [`REFINE_PIXEL_WORK`] for refinement records on page streams).
#[inline(always)]
pub(super) fn check_pixel_budget(
    w: i32,
    h: i32,
    work: usize,
    total: &mut usize,
    max_total: usize,
) -> Result<(), Jb2Error> {
    let pixels = (w.max(0) as usize).saturating_mul(h.max(0) as usize);
    if pixels > MAX_SYMBOL_PIXELS {
        return Err(Jb2Error::ImageTooLarge);
    }
    *total = total.saturating_add(pixels.saturating_mul(work));
    // Reject *before* the caller decodes the bitmap, so the running total is a
    // hard ceiling — not "the cap plus one more symbol". `max_total` is the
    // per-page cap on page streams, the higher dictionary ceiling on Djbz.
    if *total > max_total {
        return Err(Jb2Error::ImageTooLarge);
    }
    Ok(())
}

#[inline(always)]
pub(super) fn check_symbol_decode_budget(
    zp: &ZpDecoder<'_>,
    w: i32,
    h: i32,
    work: usize,
    total: &mut usize,
    max_total: usize,
) -> Result<(), Jb2Error> {
    check_pixel_budget(w, h, work, total, max_total)?;
    // Once the ZP coder has emitted more synthetic `0xFF` padding than the
    // look-ahead slack, every remaining bit is provably fill: real input is
    // exhausted and we are spinning. Bail immediately — the in-window symbol we
    // were about to decode is still size-capped by `check_pixel_budget` above.
    if zp.synthetic_bytes() > ZP_EOF_SLACK_BYTES {
        return Err(Jb2Error::Truncated);
    }
    Ok(())
}

/// Check that blitting a symbol won't exceed the total blit-work budget.
///
/// Prevents DoS via repeated blitting of a large dict symbol (type 7 / matched copy)
/// which has no decode cost but O(w×h) blit cost per record.
#[inline(always)]
pub(super) fn check_blit_budget(sym: &Jbm, total: &mut usize) -> Result<(), Jb2Error> {
    let pixels = (sym.width.max(0) as usize).saturating_mul(sym.height.max(0) as usize);
    *total = total.saturating_add(pixels);
    if *total > MAX_TOTAL_BLIT_PIXELS {
        return Err(Jb2Error::ImageTooLarge);
    }
    Ok(())
}
/// Pack a ZP context state and its precomputed probability into a single `u32`:
/// `(PROB[state] << 8) | state`.
///
/// This turns the hot-path lookup `ctx[idx] -> PROB[state]` (two serial loads)
/// into a single L1 load.
#[inline(always)]
pub(super) const fn pack_ctx_state(state: u8) -> u32 {
    ((djvu_zp::tables::PROB[state as usize] as u32) << 8) | (state as u32)
}

/// Initial packed entry for ZP context state 0.
pub(super) const INIT_CTX_ENTRY: u32 = pack_ctx_state(0);

/// Precomputed packed next-context table on LPS transitions (`(PROB[s'] << 8) | s'`).
const LPS_PACKED: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = pack_ctx_state(djvu_zp::tables::LPS_NEXT[i]);
        i += 1;
    }
    table
};

/// Precomputed packed next-context table on MPS transitions (`(PROB[s'] << 8) | s'`).
const MPS_PACKED: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = pack_ctx_state(djvu_zp::tables::MPS_NEXT[i]);
        i += 1;
    }
    table
};

/// Reusable 1-byte-per-pixel scratch rows for direct and refinement symbol
/// decoding, grown on demand and never shrunk within a stream.
///
/// Each row is zero-padded with 2 leading bytes and 3 trailing bytes
/// (`[0, 0, pixels..., 0, 0, 0]`, length `w + 5`), eliminating edge branches
/// and per-pixel bounds checks in both `decode_bitmap_direct` and
/// `decode_bitmap_ref`.
pub(super) struct RowScratch {
    pub(super) r0: Vec<u8>,
    pub(super) r1: Vec<u8>,
    pub(super) r2: Vec<u8>,
    pub(super) r3: Vec<u8>,
    pub(super) r4: Vec<u8>,
    pub(super) tmp: Vec<u8>,
}

impl RowScratch {
    pub(super) fn new() -> Self {
        Self {
            r0: Vec::new(),
            r1: Vec::new(),
            r2: Vec::new(),
            r3: Vec::new(),
            r4: Vec::new(),
            tmp: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn ensure_direct(&mut self, padded_w: usize) {
        if self.r0.len() < padded_w {
            self.r0.resize(padded_w, 0);
        }
        if self.r1.len() < padded_w {
            self.r1.resize(padded_w, 0);
        }
        if self.r2.len() < padded_w {
            self.r2.resize(padded_w, 0);
        }
    }

    #[inline]
    pub(super) fn ensure_ref(&mut self, padded_w: usize) {
        self.ensure_direct(padded_w);
        if self.r3.len() < padded_w {
            self.r3.resize(padded_w, 0);
        }
        if self.r4.len() < padded_w {
            self.r4.resize(padded_w, 0);
        }
    }
}

/// 2 KB lookup table expanding a packed MSB-first byte into 8 bytes (0 or 1).
const UNPACK_LUT: [[u8; 8]; 256] = {
    let mut lut = [[0u8; 8]; 256];
    let mut b = 0usize;
    while b < 256 {
        lut[b] = [
            ((b >> 7) & 1) as u8,
            ((b >> 6) & 1) as u8,
            ((b >> 5) & 1) as u8,
            ((b >> 4) & 1) as u8,
            ((b >> 3) & 1) as u8,
            ((b >> 2) & 1) as u8,
            ((b >> 1) & 1) as u8,
            (b & 1) as u8,
        ];
        b += 1;
    }
    lut
};

/// Pack one decoded row (1 byte per pixel, 0 or 1) into packed Jbm storage
/// (1 bit per pixel, MSB-first within byte).
#[inline(always)]
pub(super) fn pack_row_into(src: &[u8], width: usize, dst: &mut [u8]) {
    let full_bytes = width / 8;
    let rem = width & 7;
    for (i, d) in dst[..full_bytes].iter_mut().enumerate() {
        let s: &[u8; 8] = src[i * 8..i * 8 + 8].try_into().unwrap();
        *d = pack_byte(s);
    }
    if rem > 0 {
        let base = full_bytes * 8;
        let mut byte_val = 0u8;
        for j in 0..rem {
            byte_val |= (src[base + j] & 1) << (7 - j);
        }
        dst[full_bytes] = byte_val;
    }
}

/// Unpack one Jbm row (packed, MSB-first) into a 1-byte-per-pixel scratch
/// buffer. Caller ensures `dst.len() >= width`.
#[inline(always)]
pub(super) fn unpack_row_into(src: &[u8], width: usize, dst: &mut [u8]) {
    let full_bytes = width / 8;
    let rem = width & 7;
    for (i, &b) in src[..full_bytes].iter().enumerate() {
        dst[i * 8..i * 8 + 8].copy_from_slice(&UNPACK_LUT[b as usize]);
    }
    if rem > 0 {
        let b = src[full_bytes];
        dst[full_bytes * 8..width].copy_from_slice(&UNPACK_LUT[b as usize][..rem]);
    }
}

/// Refill the ZP bit buffer by up to 2 bytes at a time while preserving exact
/// byte-for-byte `pos` and `synthetic_bytes()` semantics near/past EOF.
#[inline(always)]
pub(super) fn zp_refill(zp: &mut ZpDecoder<'_>) {
    let data = zp.data;
    let mut bit_buf = zp.bit_buf;
    let mut bit_count = zp.bit_count;
    let mut pos = zp.pos;
    while bit_count <= 16 && data.len().saturating_sub(pos) >= 2 {
        let word = u16::from_be_bytes([data[pos], data[pos + 1]]) as u32;
        bit_buf = (bit_buf << 16) | word;
        bit_count += 16;
        pos += 2;
    }
    while bit_count <= 24 {
        let b = if pos < data.len() { data[pos] } else { 0xff };
        pos = pos.wrapping_add(1);
        bit_buf = (bit_buf << 8) | (b as u32);
        bit_count += 8;
    }
    zp.bit_buf = bit_buf;
    zp.bit_count = bit_count;
    zp.pos = pos;
}

/// Outlined cold path for ZP decoding when `z > fence` on a packed `(PROB<<8)|state`
/// context slot. Returns `(bit as u64) | ((a_out as u64) << 16) | ((fence_out as u64) << 32)`
/// in a single 64-bit register (`x0`/`rax`), avoiding stack `sret` spills.
#[cold]
#[inline(never)]
pub(super) fn decode_slow_packed(
    zp: &mut ZpDecoder<'_>,
    a_val: u32,
    slot: &mut u32,
    z: u32,
) -> u64 {
    use djvu_zp::tables::THRESHOLD;

    let state = (*slot & 0xff) as usize;
    let mps_bit = state & 1;
    let boundary = 0x6000u32 + ((a_val + z) >> 2);
    let z_clamped = z.min(boundary);
    if z_clamped > zp.c {
        let complement = 0x10000u32 - z_clamped;
        let a_new = (a_val + complement) & 0xffff;
        let c_new = (zp.c + complement) & 0xffff;
        *slot = LPS_PACKED[state];
        let shift = (a_new as u16).leading_ones();
        zp.bit_count -= shift as i32;
        let a_out = (a_new << shift) & 0xffff;
        let mask = (1u32 << (shift & 31)).wrapping_sub(1);
        zp.c = ((c_new << shift) | (zp.bit_buf >> (zp.bit_count as u32 & 31)) & mask) & 0xffff;
        if zp.bit_count < 16 {
            zp_refill(zp);
        }
        let bit = (1 - mps_bit) as u64;
        bit | ((a_out as u64) << 16) | ((zp.c.min(0x7fff) as u64) << 32)
    } else {
        if a_val >= THRESHOLD[state] as u32 {
            *slot = MPS_PACKED[state];
        }
        zp.bit_count -= 1;
        let a_out = (z_clamped << 1) & 0xffff;
        zp.c = ((zp.c << 1) | (zp.bit_buf >> (zp.bit_count as u32 & 31)) & 1) & 0xffff;
        if zp.bit_count < 16 {
            zp_refill(zp);
        }
        let bit = mps_bit as u64;
        bit | ((a_out as u64) << 16) | ((zp.c.min(0x7fff) as u64) << 32)
    }
}

pub(super) fn decode_bitmap_direct(
    zp: &mut ZpDecoder<'_>,
    ctx: &mut [u32; 1024],
    width: i32,
    height: i32,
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
    let mut bm = Jbm::new_from_pool(width, height, pool);
    let w = width as usize;
    let h = height as usize;
    let stride = bm.stride();
    debug_assert_eq!(bm.data.len(), stride * h);

    // Zero-padded scratch rows: [0, 0, pixels(0..w), 0, 0, 0].
    let padded_w = w + 5;
    scratch.ensure_direct(padded_w);
    let s_curr = &mut scratch.r0;
    let s_prev1 = &mut scratch.r1;
    let s_prev2 = &mut scratch.r2;

    s_prev1[..padded_w].fill(0);
    s_prev2[..padded_w].fill(0);
    s_curr[0] = 0;
    s_curr[1] = 0;
    s_curr[w + 2] = 0;
    s_curr[w + 3] = 0;
    s_curr[w + 4] = 0;

    // Only `a` and `fence` are touched on the hot `z <= fence` fast path;
    // the remaining ZP fields stay in `zp` and are touched only in the cold path.
    let mut a: u32 = zp.a;
    let mut fence: u32 = zp.fence;

    for row in (0..h).rev() {
        let mut r2 = ((s_prev2[2] as usize) << 1) | (s_prev2[3] as usize);
        let mut r1 =
            ((s_prev1[2] as usize) << 2) | ((s_prev1[3] as usize) << 1) | (s_prev1[4] as usize);
        // Split the 2-bit current-row history into `r0_hi` (bit[x-2] << 1, known a
        // full iteration early) and `prev_bit` (bit[x-1]). Because `base` below has
        // zero dependency on `prev_bit`, loading both `ctx[base]` and `ctx[base | 1]`
        // (adjacent u32s in the same cache line) hides the 4-cycle L1d load off the
        // loop-carried critical path and replaces it with a 1-cycle select.
        let mut r0_hi: usize = 0;
        let mut prev_bit = false;

        let curr_s = &mut s_curr[2..2 + w];
        let rp2_s = &s_prev2[4..4 + w];
        let rp1_s = &s_prev1[5..5 + w];

        let mut x = 0usize;
        while x < w {
            let base = ((r2 << 7) | (r1 << 2) | r0_hi) & 1022;
            if base == 0 && !prev_bit {
                let e0 = ctx[0];
                if (e0 & 1) == 0 {
                    let p0 = e0 >> 8;
                    let step8 = p0 << 3;
                    while x + 8 <= w && a + step8 <= fence {
                        let w2 = u64::from_ne_bytes(rp2_s[x..x + 8].try_into().unwrap());
                        let w1 = u64::from_ne_bytes(rp1_s[x..x + 8].try_into().unwrap());
                        if (w2 | w1) != 0 {
                            break;
                        }
                        curr_s[x..x + 8].copy_from_slice(&[0u8; 8]);
                        a += step8;
                        x += 8;
                    }
                    let step4 = p0 << 2;
                    while x + 4 <= w && a + step4 <= fence {
                        let w2 = u32::from_ne_bytes(rp2_s[x..x + 4].try_into().unwrap());
                        let w1 = u32::from_ne_bytes(rp1_s[x..x + 4].try_into().unwrap());
                        if (w2 | w1) != 0 {
                            break;
                        }
                        curr_s[x..x + 4].copy_from_slice(&[0u8; 4]);
                        a += step4;
                        x += 4;
                    }
                    if x >= w {
                        break;
                    }
                }
            } else if base == 1022 && prev_bit {
                let e1 = ctx[1023];
                if (e1 & 1) != 0 {
                    let step4 = (e1 >> 8) << 2;
                    while x + 4 <= w && a + step4 <= fence {
                        let w2 = u32::from_ne_bytes(rp2_s[x..x + 4].try_into().unwrap());
                        let w1 = u32::from_ne_bytes(rp1_s[x..x + 4].try_into().unwrap());
                        if (w2 & w1) != 0x0101_0101 {
                            break;
                        }
                        curr_s[x..x + 4].copy_from_slice(&[1u8; 4]);
                        a += step4;
                        x += 4;
                    }
                    if x >= w {
                        break;
                    }
                }
            }

            let pair = (ctx[base] as u64) | ((ctx[base | 1] as u64) << 32);
            let entry = (pair >> ((prev_bit as u32) << 5)) as u32;
            let z = a + (entry >> 8);
            let bit = if z <= fence {
                a = z;
                (entry & 1) != 0
            } else {
                let cidx = base | (prev_bit as usize);
                let packed = decode_slow_packed(zp, a, &mut ctx[cidx], z);
                a = ((packed >> 16) & 0xffff) as u32;
                fence = (packed >> 32) as u32;
                (packed & 1) != 0
            };
            curr_s[x] = bit as u8;
            r2 = ((r2 << 1) & 0b111) | (rp2_s[x] as usize);
            r1 = ((r1 << 1) & 0b11111) | (rp1_s[x] as usize);
            r0_hi = (prev_bit as usize) << 1;
            prev_bit = bit;
            x += 1;
        }

        pack_row_into(
            &s_curr[2..2 + w],
            w,
            &mut bm.data[row * stride..(row + 1) * stride],
        );
        // Rotate: prev2 <- prev1, prev1 <- curr, curr <- old prev2 (reused).
        core::mem::swap(s_prev2, s_prev1);
        core::mem::swap(s_prev1, s_curr);
    }

    zp.a = a;
    zp.fence = fence;

    Ok(bm)
}
