//! Cache-blocked, register-blocked bit-exact (`to_bits()`) convolution kernels
//! for `conv2d_3x3_s1_relu`, `conv2d_3x3_s2_relu`, `dec_stage`, and `conv2d_1x1`.
//!
//! Preserves exact left-to-right non-FMA IEEE-754 summation (`acc = acc + w * x`)
//! across ARM64 NEON, x86_64 AVX2, WASM SIMD128, and scalar fallbacks.

use std::cell::RefCell;

use crate::{add_1x1_4oc, relu_slice, slice_has_nonzero, ChwOutPtr, ConvParams};
#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
use crate::{
    gemm_1x16_triples, gemm_1x8_triples, gemm_4x16_packed_triples, gemm_4x8_packed_triples,
    pack_s1_row, pack_s2_row,
};
use scan_primitives::parallel::prelude::*;

/// Maximum disjoint spatial tiles processed together in one strip.
const MAX_STRIP_TILES: usize = 8;

/// Input source for 3x3 stride-1 convolutions: either a single contiguous CHW
/// tensor or a logical channel concatenation `(a, b)` (avoiding `dec_stage`'s
/// skip-connection copy).
pub(crate) enum InputSource<'a> {
    Single(&'a [f32]),
    Pair {
        a: &'a [f32],
        c_a: usize,
        b: &'a [f32],
    },
}

impl<'a> InputSource<'a> {
    #[inline(always)]
    fn channel_plane(&self, ic: usize, plane: usize) -> &'a [f32] {
        match *self {
            Self::Single(s) => &s[ic.wrapping_mul(plane)..ic.wrapping_add(1).wrapping_mul(plane)],
            Self::Pair { a, c_a, b } => {
                if ic < c_a {
                    &a[ic.wrapping_mul(plane)..ic.wrapping_add(1).wrapping_mul(plane)]
                } else {
                    let j = ic.wrapping_sub(c_a);
                    &b[j.wrapping_mul(plane)..j.wrapping_add(1).wrapping_mul(plane)]
                }
            }
        }
    }
}

/// Returns `true` when every bias is not `-0.0`, guaranteeing in IEEE-754
/// round-to-nearest-even that `acc` can never become `-0.0` at any step so
/// skipping all-zero input channels/tiles with finite weights is bit-exact
/// even without a trailing ReLU.
#[inline(always)]
fn can_skip_zeros_without_relu(p: &ConvParams) -> bool {
    const NEG_ZERO_BITS: u32 = (-0.0f32).to_bits();
    p.all_weights_finite && !p.b.iter().any(|v| v.to_bits() == NEG_ZERO_BITS)
}

struct StripScratch {
    cols: Vec<f32>,
    nz: [Vec<u32>; MAX_STRIP_TILES],
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    stage: [[f32; MAX_STRIP_TILES * 4]; 16],
}

impl StripScratch {
    fn new() -> Self {
        Self {
            cols: Vec::new(),
            nz: std::array::from_fn(|_| Vec::new()),
            #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
            stage: [[0.0; MAX_STRIP_TILES * 4]; 16],
        }
    }

    #[inline(always)]
    fn ensure(&mut self, min_cols: usize, min_nz: usize) {
        if self.cols.len() < min_cols {
            self.cols.resize(min_cols, 0.0);
        }
        for v in &mut self.nz {
            v.clear();
            if v.capacity() < min_nz {
                v.reserve(min_nz);
            }
        }
    }
}

struct PanelScratch {
    panel: Vec<f32>,
    nz_ics: Vec<u32>,
}

impl PanelScratch {
    fn new() -> Self {
        Self {
            panel: Vec::new(),
            nz_ics: Vec::new(),
        }
    }

    #[inline(always)]
    fn ensure(&mut self, min_panel: usize, min_ics: usize) {
        if self.panel.len() < min_panel {
            self.panel.resize(min_panel, 0.0);
        }
        self.nz_ics.clear();
        if self.nz_ics.capacity() < min_ics {
            self.nz_ics.reserve(min_ics);
        }
    }
}

thread_local! {
    static STRIP_SCRATCH: RefCell<StripScratch> = RefCell::new(StripScratch::new());
    static PANEL_SCRATCH: RefCell<PanelScratch> = RefCell::new(PanelScratch::new());
}

// ============================================================================
// ARM64 NEON TW=4 register-blocked 16x4 / 8x4 / 4x4 / 1x4 + uniform 16x1 / 8x1
// ============================================================================

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod neon_3x3 {
    use super::*;
    use core::arch::aarch64::{
        float32x4_t, vaddq_f32, vandq_u32, vceqq_f32, vceqq_u32, vdupq_laneq_f32, vdupq_laneq_u32,
        vdupq_n_f32, vextq_f32, vgetq_lane_f32, vld1q_f32, vld2q_f32, vmaxq_f32, vminvq_u32,
        vmulq_f32, vmulq_laneq_f32, vreinterpretq_u32_f32, vst1q_f32,
    };

    /// Returns `true` iff all 4 lanes of `v0`, `v1`, `v2` each match their own
    /// lane 0 in exact IEEE-754 `to_bits()`.
    #[inline(always)]
    unsafe fn triple_is_uniform_bits(v0: float32x4_t, v1: float32x4_t, v2: float32x4_t) -> bool {
        let u0 = vreinterpretq_u32_f32(v0);
        let u1 = vreinterpretq_u32_f32(v1);
        let u2 = vreinterpretq_u32_f32(v2);
        let c0 = vceqq_u32(u0, vdupq_laneq_u32::<0>(u0));
        let c1 = vceqq_u32(u1, vdupq_laneq_u32::<0>(u1));
        let c2 = vceqq_u32(u2, vdupq_laneq_u32::<0>(u2));
        vminvq_u32(vandq_u32(vandq_u32(c0, c1), c2)) != 0
    }

    /// Pack 1 stride-1 row-triple (`TW = 4`, 12 floats) into `dst`, returning
    /// `(wrote, uniform_bits)`.
    #[inline(always)]
    fn pack_s1_row_4_nz(
        src_row: &[f32],
        x_start: usize,
        at_left: bool,
        at_right: bool,
        skip_zeros: bool,
        check_uniform: bool,
        dst: &mut [f32],
    ) -> (bool, bool) {
        if !at_left && !at_right {
            debug_assert!(x_start >= 1 && x_start + 5 <= src_row.len() && dst.len() >= 12);
            // SAFETY: `!at_left && !at_right` guarantees `sp[0..6]` and `dp[0..12]` are in bounds.
            unsafe {
                let sp = src_row.as_ptr().add(x_start.wrapping_sub(1));
                let v0 = vld1q_f32(sp);
                let v2 = vld1q_f32(sp.add(2));
                if skip_zeros {
                    let z = vdupq_n_f32(0.0);
                    let az = vandq_u32(vceqq_f32(v0, z), vceqq_f32(v2, z));
                    if vminvq_u32(az) != 0 {
                        return (false, true);
                    }
                }
                let v1 = vld1q_f32(sp.add(1));
                let dp = dst.as_mut_ptr();
                vst1q_f32(dp, v0);
                vst1q_f32(dp.add(4), v1);
                vst1q_f32(dp.add(8), v2);
                let unif = !check_uniform || triple_is_uniform_bits(v0, v1, v2);
                return (true, unif);
            }
        }
        let w = src_row.len();
        let win_lo = x_start.saturating_sub(1);
        let win_hi = x_start.wrapping_add(5).min(w);
        if skip_zeros && !slice_has_nonzero(&src_row[win_lo..win_hi]) {
            return (false, true);
        }
        if at_left {
            dst[0] = 0.0;
            dst[1..4].copy_from_slice(&src_row[0..3]);
        } else {
            dst[0..4].copy_from_slice(&src_row[x_start.wrapping_sub(1)..x_start.wrapping_add(3)]);
        }
        dst[4..8].copy_from_slice(&src_row[x_start..x_start.wrapping_add(4)]);
        if at_right {
            dst[8..11].copy_from_slice(&src_row[x_start.wrapping_add(1)..x_start.wrapping_add(4)]);
            dst[11] = 0.0;
        } else {
            dst[8..12].copy_from_slice(&src_row[x_start.wrapping_add(1)..x_start.wrapping_add(5)]);
        }
        let unif = if check_uniform {
            unsafe {
                let dp = dst.as_ptr();
                triple_is_uniform_bits(vld1q_f32(dp), vld1q_f32(dp.add(4)), vld1q_f32(dp.add(8)))
            }
        } else {
            false
        };
        (true, unif)
    }

    /// Pack 1 stride-2 row-triple (`TW = 4`, 12 floats) into `dst`, returning
    /// `(wrote, uniform_bits)`.
    #[inline(always)]
    fn pack_s2_row_4_nz(
        src_row: &[f32],
        ix_start: usize,
        interior_x: bool,
        skip_zeros: bool,
        check_uniform: bool,
        dst: &mut [f32],
    ) -> (bool, bool) {
        if interior_x {
            debug_assert!(ix_start >= 1 && ix_start + 8 <= src_row.len() && dst.len() >= 12);
            // SAFETY: `interior_x` guarantees `sp[0..9]` and `dp[0..12]` are in bounds.
            unsafe {
                let sp = src_row.as_ptr().add(ix_start.wrapping_sub(1));
                let p0 = vld2q_f32(sp);
                let last = *sp.add(8);
                if skip_zeros && last == 0.0 {
                    let z = vdupq_n_f32(0.0);
                    let az = vandq_u32(vceqq_f32(p0.0, z), vceqq_f32(p0.1, z));
                    if vminvq_u32(az) != 0 {
                        return (false, true);
                    }
                }
                let v0 = p0.0;
                let v1 = p0.1;
                let v2 = vextq_f32::<1>(p0.0, vdupq_n_f32(last));
                let dp = dst.as_mut_ptr();
                vst1q_f32(dp, v0);
                vst1q_f32(dp.add(4), v1);
                vst1q_f32(dp.add(8), v2);
                let unif = !check_uniform || triple_is_uniform_bits(v0, v1, v2);
                return (true, unif);
            }
        }
        let w = src_row.len();
        let win_lo = ix_start.saturating_sub(1);
        let win_hi = ix_start.wrapping_add(8).min(w);
        if skip_zeros && !slice_has_nonzero(&src_row[win_lo..win_hi]) {
            return (false, true);
        }
        for j in 0..4usize {
            let ix = ix_start.wrapping_add(j.wrapping_mul(2));
            dst[j] = if ix > 0 {
                src_row[ix.wrapping_sub(1)]
            } else {
                0.0
            };
            dst[4 + j] = src_row[ix];
            dst[8 + j] = if ix.wrapping_add(1) < w {
                src_row[ix.wrapping_add(1)]
            } else {
                0.0
            };
        }
        let unif = if check_uniform {
            unsafe {
                let dp = dst.as_ptr();
                triple_is_uniform_bits(vld1q_f32(dp), vld1q_f32(dp.add(4)), vld1q_f32(dp.add(8)))
            }
        } else {
            false
        };
        (true, unif)
    }

    /// Hoisted stride-1 strip packer for `nt >= 1` consecutive `TW = 4` tiles
    /// on any interior row `y` (`0 < y < h - 1`, `w >= 8`), handling left/right
    /// borders (`ox0 == 0` and/or `ox0 + nt*4 == w`) directly in NEON registers.
    ///
    /// Uses a sliding NEON window (`1` `vld1q_f32` load per tile instead of `3`,
    /// extracting tap 1 / tap 2 via `vextq_f32`), raw pointer writes to `cols` and
    /// `nz` (zero bounds checks / `Vec::push` branches), and skips redundant zero
    /// scans on the dense `a` half of `InputSource::Pair`.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn pack_s1_strip_4_row_run(
        src: &InputSource<'_>,
        ic_start: usize,
        ic_end: usize,
        w: usize,
        plane: usize,
        y: usize,
        ox0: usize,
        nt: usize,
        tile_stride: usize,
        skip_zeros: bool,
        sc: &mut StripScratch,
    ) {
        use core::arch::aarch64::vsetq_lane_f32;
        let mut col_ptrs = [core::ptr::null_mut::<f32>(); MAX_STRIP_TILES];
        let mut nz_ptrs = [core::ptr::null_mut::<u32>(); MAX_STRIP_TILES];
        let mut nz_lens = [0usize; MAX_STRIP_TILES];
        let cols_base = sc.cols.as_mut_ptr();
        let max_nz = ic_end.wrapping_sub(ic_start).wrapping_mul(3);
        for t in 0..nt {
            col_ptrs[t] = cols_base.add(t.wrapping_mul(tile_stride));
            sc.nz[t].clear();
            assert!(sc.nz[t].capacity() >= max_nz);
            nz_ptrs[t] = sc.nz[t].as_mut_ptr();
        }
        let z = vdupq_n_f32(0.0);
        let at_left = ox0 == 0;
        let at_right = ox0.wrapping_add(nt.wrapping_mul(4)) == w;
        let row_top_base = y.wrapping_sub(1).wrapping_mul(w);
        let dense_a_end = match *src {
            InputSource::Single(_) => 0,
            InputSource::Pair { c_a, .. } => c_a,
        };

        macro_rules! pack_row {
            ($row_p:expr, $k_val:expr, $do_skip:expr) => {{
                let kv = $k_val as u32;
                let mut cur = if at_left {
                    vextq_f32::<3>(z, vld1q_f32($row_p))
                } else {
                    vld1q_f32($row_p.add(ox0.wrapping_sub(1)))
                };
                for t in 0..nt {
                    let is_last_edge = at_right && t.wrapping_add(1) == nt;
                    let next = if is_last_edge {
                        vsetq_lane_f32::<0>(*$row_p.add(w.wrapping_sub(1)), z)
                    } else {
                        vld1q_f32($row_p.add(ox0.wrapping_add(t.wrapping_mul(4)).wrapping_add(3)))
                    };
                    let v2 = vextq_f32::<2>(cur, next);
                    if !$do_skip || vminvq_u32(vandq_u32(vceqq_f32(cur, z), vceqq_f32(v2, z))) == 0
                    {
                        let v1 = vextq_f32::<1>(cur, next);
                        let dp = col_ptrs[t];
                        vst1q_f32(dp, cur);
                        vst1q_f32(dp.add(4), v1);
                        vst1q_f32(dp.add(8), v2);
                        col_ptrs[t] = dp.add(12);
                        *nz_ptrs[t].add(nz_lens[t]) = kv;
                        nz_lens[t] = nz_lens[t].wrapping_add(1);
                    }
                    cur = next;
                }
            }};
        }

        for ic in ic_start..ic_end {
            let in_c = src.channel_plane(ic, plane);
            let r_top = in_c.as_ptr().add(row_top_base);
            let r_mid = r_top.add(w);
            let r_bot = r_mid.add(w);
            let base_k = ic.wrapping_mul(9);
            if !skip_zeros || ic < dense_a_end {
                pack_row!(r_top, base_k, false);
                pack_row!(r_mid, base_k.wrapping_add(3), false);
                pack_row!(r_bot, base_k.wrapping_add(6), false);
            } else {
                pack_row!(r_top, base_k, true);
                pack_row!(r_mid, base_k.wrapping_add(3), true);
                pack_row!(r_bot, base_k.wrapping_add(6), true);
            }
        }
        for (nz, &len) in sc.nz.iter_mut().zip(nz_lens.iter()).take(nt) {
            nz.set_len(len);
        }
    }

    /// Packs `tiles` (all `TW = 4`) for channels `ic_start..ic_end` with `ic` OUTER
    /// and `tile` INNER so input planes are scanned linearly once per channel.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn pack_s1_strip_4(
        src: &InputSource<'_>,
        ic_start: usize,
        ic_end: usize,
        h: usize,
        w: usize,
        tiles: &[(usize, usize)],
        tile_stride: usize,
        skip_zeros: bool,
        check_uniform: bool,
        sc: &mut StripScratch,
        uniform_out: &mut [bool; MAX_STRIP_TILES],
    ) {
        let plane = h.wrapping_mul(w);
        let nt = tiles.len();
        if !check_uniform && nt > 0 && w >= 8 {
            let (y0, ox0) = tiles[0];
            if y0 > 0 && y0.wrapping_add(1) < h {
                let mut contiguous = true;
                for (t, &(ty, tox)) in tiles.iter().enumerate() {
                    if ty != y0 || tox != ox0.wrapping_add(t.wrapping_mul(4)) {
                        contiguous = false;
                        break;
                    }
                }
                if contiguous && ox0.wrapping_add(nt.wrapping_mul(4)) <= w {
                    for u in uniform_out.iter_mut().take(nt) {
                        *u = false;
                    }
                    // SAFETY: interior row `y0`, `w >= 8`, contiguous tiles in `0..=w`,
                    // and `sc.ensure` reserved `nt * tile_stride` floats and `(ic_end - ic_start) * 3` nz.
                    unsafe {
                        pack_s1_strip_4_row_run(
                            src,
                            ic_start,
                            ic_end,
                            w,
                            plane,
                            y0,
                            ox0,
                            nt,
                            tile_stride,
                            skip_zeros,
                            sc,
                        );
                    }
                    return;
                }
            }
        }
        let mut dst_offs = [0usize; MAX_STRIP_TILES];
        for (nz, u) in sc.nz.iter_mut().zip(uniform_out.iter_mut()).take(nt) {
            nz.clear();
            *u = check_uniform;
        }
        for ic in ic_start..ic_end {
            let in_c = src.channel_plane(ic, plane);
            let base_k = ic.wrapping_mul(9);
            for (t, &(y, ox)) in tiles.iter().enumerate() {
                let col_base = t.wrapping_mul(tile_stride);
                let mut d = dst_offs[t];
                let at_left = ox == 0;
                let at_right = ox.wrapping_add(4) == w;
                let mut u = uniform_out[t];
                if y > 0 {
                    let ro = y.wrapping_sub(1).wrapping_mul(w);
                    let (wrote, row_u) = pack_s1_row_4_nz(
                        &in_c[ro..ro.wrapping_add(w)],
                        ox,
                        at_left,
                        at_right,
                        skip_zeros,
                        u,
                        &mut sc.cols
                            [col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)],
                    );
                    if wrote {
                        sc.nz[t].push(base_k as u32);
                        d = d.wrapping_add(12);
                        u &= row_u;
                    }
                } else if !skip_zeros {
                    sc.cols[col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)]
                        .fill(0.0);
                    sc.nz[t].push(base_k as u32);
                    d = d.wrapping_add(12);
                }
                {
                    let ro = y.wrapping_mul(w);
                    let (wrote, row_u) = pack_s1_row_4_nz(
                        &in_c[ro..ro.wrapping_add(w)],
                        ox,
                        at_left,
                        at_right,
                        skip_zeros,
                        u,
                        &mut sc.cols
                            [col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)],
                    );
                    if wrote {
                        sc.nz[t].push(base_k.wrapping_add(3) as u32);
                        d = d.wrapping_add(12);
                        u &= row_u;
                    }
                }
                if y.wrapping_add(1) < h {
                    let ro = y.wrapping_add(1).wrapping_mul(w);
                    let (wrote, row_u) = pack_s1_row_4_nz(
                        &in_c[ro..ro.wrapping_add(w)],
                        ox,
                        at_left,
                        at_right,
                        skip_zeros,
                        u,
                        &mut sc.cols
                            [col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)],
                    );
                    if wrote {
                        sc.nz[t].push(base_k.wrapping_add(6) as u32);
                        d = d.wrapping_add(12);
                        u &= row_u;
                    }
                } else if !skip_zeros {
                    sc.cols[col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)]
                        .fill(0.0);
                    sc.nz[t].push(base_k.wrapping_add(6) as u32);
                    d = d.wrapping_add(12);
                }
                dst_offs[t] = d;
                uniform_out[t] = u;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn pack_s2_strip_4(
        input: &[f32],
        ic_start: usize,
        ic_end: usize,
        h: usize,
        w: usize,
        tiles: &[(usize, usize)],
        tile_stride: usize,
        skip_zeros: bool,
        check_uniform: bool,
        sc: &mut StripScratch,
        uniform_out: &mut [bool; MAX_STRIP_TILES],
    ) {
        let in_plane = h.wrapping_mul(w);
        let nt = tiles.len();
        let mut dst_offs = [0usize; MAX_STRIP_TILES];
        for (nz, u) in sc.nz.iter_mut().zip(uniform_out.iter_mut()).take(nt) {
            nz.clear();
            *u = check_uniform;
        }
        for ic in ic_start..ic_end {
            let in_c = &input[ic.wrapping_mul(in_plane)..ic.wrapping_add(1).wrapping_mul(in_plane)];
            let base_k = ic.wrapping_mul(9);
            for (t, &(oy, ox)) in tiles.iter().enumerate() {
                let col_base = t.wrapping_mul(tile_stride);
                let mut d = dst_offs[t];
                let ix_start = ox.wrapping_mul(2);
                let interior_x = ix_start > 0 && ix_start.wrapping_add(7) < w;
                let mut u = uniform_out[t];
                if oy > 0 {
                    let ro = oy.wrapping_mul(2).wrapping_sub(1).wrapping_mul(w);
                    let (wrote, row_u) = pack_s2_row_4_nz(
                        &in_c[ro..ro.wrapping_add(w)],
                        ix_start,
                        interior_x,
                        skip_zeros,
                        u,
                        &mut sc.cols
                            [col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)],
                    );
                    if wrote {
                        sc.nz[t].push(base_k as u32);
                        d = d.wrapping_add(12);
                        u &= row_u;
                    }
                } else if !skip_zeros {
                    sc.cols[col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)]
                        .fill(0.0);
                    sc.nz[t].push(base_k as u32);
                    d = d.wrapping_add(12);
                }
                {
                    let ro = oy.wrapping_mul(2).wrapping_mul(w);
                    let (wrote, row_u) = pack_s2_row_4_nz(
                        &in_c[ro..ro.wrapping_add(w)],
                        ix_start,
                        interior_x,
                        skip_zeros,
                        u,
                        &mut sc.cols
                            [col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)],
                    );
                    if wrote {
                        sc.nz[t].push(base_k.wrapping_add(3) as u32);
                        d = d.wrapping_add(12);
                        u &= row_u;
                    }
                }
                if oy.wrapping_mul(2).wrapping_add(1) < h {
                    let ro = oy.wrapping_mul(2).wrapping_add(1).wrapping_mul(w);
                    let (wrote, row_u) = pack_s2_row_4_nz(
                        &in_c[ro..ro.wrapping_add(w)],
                        ix_start,
                        interior_x,
                        skip_zeros,
                        u,
                        &mut sc.cols
                            [col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)],
                    );
                    if wrote {
                        sc.nz[t].push(base_k.wrapping_add(6) as u32);
                        d = d.wrapping_add(12);
                        u &= row_u;
                    }
                } else if !skip_zeros {
                    sc.cols[col_base.wrapping_add(d)..col_base.wrapping_add(d).wrapping_add(12)]
                        .fill(0.0);
                    sc.nz[t].push(base_k.wrapping_add(6) as u32);
                    d = d.wrapping_add(12);
                }
                dst_offs[t] = d;
                uniform_out[t] = u;
            }
        }
    }

    /// Zero-spill 16-output-channel x 4-column NEON microkernel (16 accumulators +
    /// 1 activation + 4 weights = 21/32 regs, ~57 GFLOP/s on M3 Pro, exact non-FMA).
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    unsafe fn gemm_16x4_packed_triples(
        wp0: *const f32,
        wp1: *const f32,
        col: *const f32,
        nz_bases: &[u32],
        bias: *const f32,
        init_from_bias: bool,
        relu: bool,
        out_base: *mut f32,
        out_plane: usize,
    ) {
        let mut p = out_base;
        let (mut a0, mut a1, mut a2, mut a3);
        let (mut a4, mut a5, mut a6, mut a7);
        let (mut a8, mut a9, mut a10, mut a11);
        let (mut a12, mut a13, mut a14, mut a15);
        if init_from_bias {
            let b0 = vld1q_f32(bias);
            let b1 = vld1q_f32(bias.add(4));
            let b2 = vld1q_f32(bias.add(8));
            let b3 = vld1q_f32(bias.add(12));
            a0 = vdupq_laneq_f32::<0>(b0);
            a1 = vdupq_laneq_f32::<1>(b0);
            a2 = vdupq_laneq_f32::<2>(b0);
            a3 = vdupq_laneq_f32::<3>(b0);
            a4 = vdupq_laneq_f32::<0>(b1);
            a5 = vdupq_laneq_f32::<1>(b1);
            a6 = vdupq_laneq_f32::<2>(b1);
            a7 = vdupq_laneq_f32::<3>(b1);
            a8 = vdupq_laneq_f32::<0>(b2);
            a9 = vdupq_laneq_f32::<1>(b2);
            a10 = vdupq_laneq_f32::<2>(b2);
            a11 = vdupq_laneq_f32::<3>(b2);
            a12 = vdupq_laneq_f32::<0>(b3);
            a13 = vdupq_laneq_f32::<1>(b3);
            a14 = vdupq_laneq_f32::<2>(b3);
            a15 = vdupq_laneq_f32::<3>(b3);
        } else {
            a0 = vld1q_f32(p);
            p = p.add(out_plane);
            a1 = vld1q_f32(p);
            p = p.add(out_plane);
            a2 = vld1q_f32(p);
            p = p.add(out_plane);
            a3 = vld1q_f32(p);
            p = p.add(out_plane);
            a4 = vld1q_f32(p);
            p = p.add(out_plane);
            a5 = vld1q_f32(p);
            p = p.add(out_plane);
            a6 = vld1q_f32(p);
            p = p.add(out_plane);
            a7 = vld1q_f32(p);
            p = p.add(out_plane);
            a8 = vld1q_f32(p);
            p = p.add(out_plane);
            a9 = vld1q_f32(p);
            p = p.add(out_plane);
            a10 = vld1q_f32(p);
            p = p.add(out_plane);
            a11 = vld1q_f32(p);
            p = p.add(out_plane);
            a12 = vld1q_f32(p);
            p = p.add(out_plane);
            a13 = vld1q_f32(p);
            p = p.add(out_plane);
            a14 = vld1q_f32(p);
            p = p.add(out_plane);
            a15 = vld1q_f32(p);
        }

        let mut cp = col;
        macro_rules! step {
            ($c_ptr:expr, $w0_ptr:expr, $w1_ptr:expr) => {{
                let v = vld1q_f32($c_ptr);
                let w0 = vld1q_f32($w0_ptr);
                let w1 = vld1q_f32($w0_ptr.add(4));
                let w2 = vld1q_f32($w1_ptr);
                let w3 = vld1q_f32($w1_ptr.add(4));
                a0 = vaddq_f32(a0, vmulq_laneq_f32::<0>(v, w0));
                a1 = vaddq_f32(a1, vmulq_laneq_f32::<1>(v, w0));
                a2 = vaddq_f32(a2, vmulq_laneq_f32::<2>(v, w0));
                a3 = vaddq_f32(a3, vmulq_laneq_f32::<3>(v, w0));
                a4 = vaddq_f32(a4, vmulq_laneq_f32::<0>(v, w1));
                a5 = vaddq_f32(a5, vmulq_laneq_f32::<1>(v, w1));
                a6 = vaddq_f32(a6, vmulq_laneq_f32::<2>(v, w1));
                a7 = vaddq_f32(a7, vmulq_laneq_f32::<3>(v, w1));
                a8 = vaddq_f32(a8, vmulq_laneq_f32::<0>(v, w2));
                a9 = vaddq_f32(a9, vmulq_laneq_f32::<1>(v, w2));
                a10 = vaddq_f32(a10, vmulq_laneq_f32::<2>(v, w2));
                a11 = vaddq_f32(a11, vmulq_laneq_f32::<3>(v, w2));
                a12 = vaddq_f32(a12, vmulq_laneq_f32::<0>(v, w3));
                a13 = vaddq_f32(a13, vmulq_laneq_f32::<1>(v, w3));
                a14 = vaddq_f32(a14, vmulq_laneq_f32::<2>(v, w3));
                a15 = vaddq_f32(a15, vmulq_laneq_f32::<3>(v, w3));
            }};
        }

        for &kb in nz_bases {
            let off = (kb as usize).wrapping_mul(8);
            let p0 = wp0.add(off);
            let p1 = wp1.add(off);
            step!(cp, p0, p1);
            step!(cp.add(4), p0.add(8), p1.add(8));
            step!(cp.add(8), p0.add(16), p1.add(16));
            cp = cp.add(12);
        }

        if relu {
            let z = vdupq_n_f32(0.0);
            a0 = vmaxq_f32(a0, z);
            a1 = vmaxq_f32(a1, z);
            a2 = vmaxq_f32(a2, z);
            a3 = vmaxq_f32(a3, z);
            a4 = vmaxq_f32(a4, z);
            a5 = vmaxq_f32(a5, z);
            a6 = vmaxq_f32(a6, z);
            a7 = vmaxq_f32(a7, z);
            a8 = vmaxq_f32(a8, z);
            a9 = vmaxq_f32(a9, z);
            a10 = vmaxq_f32(a10, z);
            a11 = vmaxq_f32(a11, z);
            a12 = vmaxq_f32(a12, z);
            a13 = vmaxq_f32(a13, z);
            a14 = vmaxq_f32(a14, z);
            a15 = vmaxq_f32(a15, z);
        }

        let mut d = out_base;
        vst1q_f32(d, a0);
        d = d.add(out_plane);
        vst1q_f32(d, a1);
        d = d.add(out_plane);
        vst1q_f32(d, a2);
        d = d.add(out_plane);
        vst1q_f32(d, a3);
        d = d.add(out_plane);
        vst1q_f32(d, a4);
        d = d.add(out_plane);
        vst1q_f32(d, a5);
        d = d.add(out_plane);
        vst1q_f32(d, a6);
        d = d.add(out_plane);
        vst1q_f32(d, a7);
        d = d.add(out_plane);
        vst1q_f32(d, a8);
        d = d.add(out_plane);
        vst1q_f32(d, a9);
        d = d.add(out_plane);
        vst1q_f32(d, a10);
        d = d.add(out_plane);
        vst1q_f32(d, a11);
        d = d.add(out_plane);
        vst1q_f32(d, a12);
        d = d.add(out_plane);
        vst1q_f32(d, a13);
        d = d.add(out_plane);
        vst1q_f32(d, a14);
        d = d.add(out_plane);
        vst1q_f32(d, a15);
    }

    /// 4x faster scalar-collapsed 16-oc kernel for bit-identical uniform `TW = 4` tiles:
    /// computes 16 output channels in 4 NEON vectors (exact same IEEE-754 ops as lane 0)
    /// and splats each channel to its 4 output pixels.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_16x1_splat4(
        wp0: *const f32,
        wp1: *const f32,
        col: *const f32,
        nz_bases: &[u32],
        bias: *const f32,
        relu: bool,
        out_base: *mut f32,
        out_plane: usize,
    ) {
        let mut a0 = vld1q_f32(bias);
        let mut a1 = vld1q_f32(bias.add(4));
        let mut a2 = vld1q_f32(bias.add(8));
        let mut a3 = vld1q_f32(bias.add(12));
        let mut cp = col;
        for &kb in nz_bases {
            let off = (kb as usize).wrapping_mul(8);
            let p0 = wp0.add(off);
            let p1 = wp1.add(off);
            for s in 0..3usize {
                let vx = vdupq_n_f32(*cp.add(s.wrapping_mul(4)));
                let q0 = p0.add(s.wrapping_mul(8));
                let q1 = p1.add(s.wrapping_mul(8));
                a0 = vaddq_f32(a0, vmulq_f32(vx, vld1q_f32(q0)));
                a1 = vaddq_f32(a1, vmulq_f32(vx, vld1q_f32(q0.add(4))));
                a2 = vaddq_f32(a2, vmulq_f32(vx, vld1q_f32(q1)));
                a3 = vaddq_f32(a3, vmulq_f32(vx, vld1q_f32(q1.add(4))));
            }
            cp = cp.add(12);
        }
        if relu {
            let z = vdupq_n_f32(0.0);
            a0 = vmaxq_f32(a0, z);
            a1 = vmaxq_f32(a1, z);
            a2 = vmaxq_f32(a2, z);
            a3 = vmaxq_f32(a3, z);
        }
        let mut d = out_base;
        vst1q_f32(d, vdupq_laneq_f32::<0>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<1>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<2>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<3>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<0>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<1>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<2>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<3>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<0>(a2));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<1>(a2));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<2>(a2));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<3>(a2));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<0>(a3));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<1>(a3));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<2>(a3));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<3>(a3));
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_8x4_packed_triples(
        wp: *const f32,
        col: *const f32,
        nz_bases: &[u32],
        bias: *const f32,
        init_from_bias: bool,
        relu: bool,
        out_base: *mut f32,
        out_plane: usize,
    ) {
        let mut p = out_base;
        let (mut a0, mut a1, mut a2, mut a3, mut a4, mut a5, mut a6, mut a7);
        if init_from_bias {
            let b0 = vld1q_f32(bias);
            let b1 = vld1q_f32(bias.add(4));
            a0 = vdupq_laneq_f32::<0>(b0);
            a1 = vdupq_laneq_f32::<1>(b0);
            a2 = vdupq_laneq_f32::<2>(b0);
            a3 = vdupq_laneq_f32::<3>(b0);
            a4 = vdupq_laneq_f32::<0>(b1);
            a5 = vdupq_laneq_f32::<1>(b1);
            a6 = vdupq_laneq_f32::<2>(b1);
            a7 = vdupq_laneq_f32::<3>(b1);
        } else {
            a0 = vld1q_f32(p);
            p = p.add(out_plane);
            a1 = vld1q_f32(p);
            p = p.add(out_plane);
            a2 = vld1q_f32(p);
            p = p.add(out_plane);
            a3 = vld1q_f32(p);
            p = p.add(out_plane);
            a4 = vld1q_f32(p);
            p = p.add(out_plane);
            a5 = vld1q_f32(p);
            p = p.add(out_plane);
            a6 = vld1q_f32(p);
            p = p.add(out_plane);
            a7 = vld1q_f32(p);
        }
        let mut cp = col;
        macro_rules! step {
            ($c_ptr:expr, $w_ptr:expr) => {{
                let v = vld1q_f32($c_ptr);
                let w0 = vld1q_f32($w_ptr);
                let w1 = vld1q_f32($w_ptr.add(4));
                a0 = vaddq_f32(a0, vmulq_laneq_f32::<0>(v, w0));
                a1 = vaddq_f32(a1, vmulq_laneq_f32::<1>(v, w0));
                a2 = vaddq_f32(a2, vmulq_laneq_f32::<2>(v, w0));
                a3 = vaddq_f32(a3, vmulq_laneq_f32::<3>(v, w0));
                a4 = vaddq_f32(a4, vmulq_laneq_f32::<0>(v, w1));
                a5 = vaddq_f32(a5, vmulq_laneq_f32::<1>(v, w1));
                a6 = vaddq_f32(a6, vmulq_laneq_f32::<2>(v, w1));
                a7 = vaddq_f32(a7, vmulq_laneq_f32::<3>(v, w1));
            }};
        }
        for &kb in nz_bases {
            let p0 = wp.add((kb as usize).wrapping_mul(8));
            step!(cp, p0);
            step!(cp.add(4), p0.add(8));
            step!(cp.add(8), p0.add(16));
            cp = cp.add(12);
        }
        if relu {
            let z = vdupq_n_f32(0.0);
            a0 = vmaxq_f32(a0, z);
            a1 = vmaxq_f32(a1, z);
            a2 = vmaxq_f32(a2, z);
            a3 = vmaxq_f32(a3, z);
            a4 = vmaxq_f32(a4, z);
            a5 = vmaxq_f32(a5, z);
            a6 = vmaxq_f32(a6, z);
            a7 = vmaxq_f32(a7, z);
        }
        let mut d = out_base;
        vst1q_f32(d, a0);
        d = d.add(out_plane);
        vst1q_f32(d, a1);
        d = d.add(out_plane);
        vst1q_f32(d, a2);
        d = d.add(out_plane);
        vst1q_f32(d, a3);
        d = d.add(out_plane);
        vst1q_f32(d, a4);
        d = d.add(out_plane);
        vst1q_f32(d, a5);
        d = d.add(out_plane);
        vst1q_f32(d, a6);
        d = d.add(out_plane);
        vst1q_f32(d, a7);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_8x1_splat4(
        wp: *const f32,
        col: *const f32,
        nz_bases: &[u32],
        bias: *const f32,
        relu: bool,
        out_base: *mut f32,
        out_plane: usize,
    ) {
        let mut a0 = vld1q_f32(bias);
        let mut a1 = vld1q_f32(bias.add(4));
        let mut cp = col;
        for &kb in nz_bases {
            let p0 = wp.add((kb as usize).wrapping_mul(8));
            for s in 0..3usize {
                let vx = vdupq_n_f32(*cp.add(s.wrapping_mul(4)));
                let q0 = p0.add(s.wrapping_mul(8));
                a0 = vaddq_f32(a0, vmulq_f32(vx, vld1q_f32(q0)));
                a1 = vaddq_f32(a1, vmulq_f32(vx, vld1q_f32(q0.add(4))));
            }
            cp = cp.add(12);
        }
        if relu {
            let z = vdupq_n_f32(0.0);
            a0 = vmaxq_f32(a0, z);
            a1 = vmaxq_f32(a1, z);
        }
        let mut d = out_base;
        vst1q_f32(d, vdupq_laneq_f32::<0>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<1>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<2>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<3>(a0));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<0>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<1>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<2>(a1));
        d = d.add(out_plane);
        vst1q_f32(d, vdupq_laneq_f32::<3>(a1));
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_4x4_packed_triples(
        wp: *const f32,
        col: *const f32,
        nz_bases: &[u32],
        bias: *const f32,
        init_from_bias: bool,
        relu: bool,
        out_base: *mut f32,
        out_plane: usize,
    ) {
        let mut p = out_base;
        let (mut a0, mut a1, mut a2, mut a3);
        if init_from_bias {
            let b0 = vld1q_f32(bias);
            a0 = vdupq_laneq_f32::<0>(b0);
            a1 = vdupq_laneq_f32::<1>(b0);
            a2 = vdupq_laneq_f32::<2>(b0);
            a3 = vdupq_laneq_f32::<3>(b0);
        } else {
            a0 = vld1q_f32(p);
            p = p.add(out_plane);
            a1 = vld1q_f32(p);
            p = p.add(out_plane);
            a2 = vld1q_f32(p);
            p = p.add(out_plane);
            a3 = vld1q_f32(p);
        }
        let mut cp = col;
        for &kb in nz_bases {
            let p0 = wp.add((kb as usize).wrapping_mul(4));
            for s in 0..3usize {
                let v = vld1q_f32(cp.add(s.wrapping_mul(4)));
                let w = vld1q_f32(p0.add(s.wrapping_mul(4)));
                a0 = vaddq_f32(a0, vmulq_laneq_f32::<0>(v, w));
                a1 = vaddq_f32(a1, vmulq_laneq_f32::<1>(v, w));
                a2 = vaddq_f32(a2, vmulq_laneq_f32::<2>(v, w));
                a3 = vaddq_f32(a3, vmulq_laneq_f32::<3>(v, w));
            }
            cp = cp.add(12);
        }
        if relu {
            let z = vdupq_n_f32(0.0);
            a0 = vmaxq_f32(a0, z);
            a1 = vmaxq_f32(a1, z);
            a2 = vmaxq_f32(a2, z);
            a3 = vmaxq_f32(a3, z);
        }
        let mut d = out_base;
        vst1q_f32(d, a0);
        d = d.add(out_plane);
        vst1q_f32(d, a1);
        d = d.add(out_plane);
        vst1q_f32(d, a2);
        d = d.add(out_plane);
        vst1q_f32(d, a3);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_1x4_triples(
        w: *const f32,
        col: *const f32,
        nz_bases: &[u32],
        bias: f32,
        init_from_bias: bool,
        relu: bool,
        out_base: *mut f32,
    ) {
        let mut a = if init_from_bias {
            vdupq_n_f32(bias)
        } else {
            vld1q_f32(out_base)
        };
        let mut cp = col;
        for &kb in nz_bases {
            let wp = w.add(kb as usize);
            let v0 = vld1q_f32(cp);
            let v1 = vld1q_f32(cp.add(4));
            let v2 = vld1q_f32(cp.add(8));
            a = vaddq_f32(a, vmulq_f32(vdupq_n_f32(*wp), v0));
            a = vaddq_f32(a, vmulq_f32(vdupq_n_f32(*wp.add(1)), v1));
            a = vaddq_f32(a, vmulq_f32(vdupq_n_f32(*wp.add(2)), v2));
            cp = cp.add(12);
        }
        if relu {
            a = vmaxq_f32(a, vdupq_n_f32(0.0));
        }
        let _ = vgetq_lane_f32::<0>(a);
        vst1q_f32(out_base, a);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_strip_4_oc_outer(
        p: &ConvParams,
        tiles: &[(usize, usize)],
        uniform: &[bool; MAX_STRIP_TILES],
        sc: &mut StripScratch,
        tile_stride: usize,
        k_len: usize,
        ow: usize,
        out_ptr: ChwOutPtr,
        out_plane: usize,
        init_from_bias: bool,
        relu: bool,
    ) {
        let c_out = p.c_out;
        let out_base = out_ptr.as_ptr();
        let packed8_stride = k_len.wrapping_mul(8);
        let blocks16 = c_out / 16;
        let single_pass = init_from_bias && relu;
        // Stage 16-oc strip writes through a thread-local 2 KiB buffer when tiles form
        // a contiguous row run and `out_plane` is a large power-of-two multiple that
        // would cause 16-way L1d set-conflict thrashing (e.g. 64x64=16 KiB, 128x128=64 KiB).
        let nt = tiles.len();
        let contiguous_stage = single_pass
            && nt >= 2
            && (out_plane & 1023) == 0
            && tiles.iter().enumerate().all(|(i, &(ty, tox))| {
                ty == tiles[0].0 && tox == tiles[0].1.wrapping_add(i.wrapping_mul(4))
            });

        for b16 in 0..blocks16 {
            let oc = b16.wrapping_mul(16);
            let b8_0 = b16.wrapping_mul(2);
            let wp0 = p.w_packed_8.as_ptr().add(b8_0.wrapping_mul(packed8_stride));
            let wp1 = wp0.add(packed8_stride);
            let bias_p = p.b.as_ptr().add(oc);
            let oc_off = oc.wrapping_mul(out_plane);
            if contiguous_stage {
                let stage_ptr = sc.stage.as_mut_ptr() as *mut f32;
                let stage_stride = MAX_STRIP_TILES * 4;
                for (t_idx, &is_uniform) in uniform.iter().enumerate().take(nt) {
                    let col = sc.cols.as_ptr().add(t_idx.wrapping_mul(tile_stride));
                    let nz = &sc.nz[t_idx];
                    let dst = stage_ptr.add(t_idx.wrapping_mul(4));
                    if is_uniform {
                        gemm_16x1_splat4(wp0, wp1, col, nz, bias_p, true, dst, stage_stride);
                    } else {
                        gemm_16x4_packed_triples(
                            wp0,
                            wp1,
                            col,
                            nz,
                            bias_p,
                            true,
                            true,
                            dst,
                            stage_stride,
                        );
                    }
                }
                let run_len = nt.wrapping_mul(4);
                let mut row_dst = out_base
                    .add(oc_off.wrapping_add(tiles[0].0.wrapping_mul(ow).wrapping_add(tiles[0].1)));
                for ch_buf in &sc.stage {
                    core::ptr::copy_nonoverlapping(ch_buf.as_ptr(), row_dst, run_len);
                    row_dst = row_dst.add(out_plane);
                }
            } else {
                for (t_idx, &(oy, ox)) in tiles.iter().enumerate() {
                    let col = sc.cols.as_ptr().add(t_idx.wrapping_mul(tile_stride));
                    let nz = &sc.nz[t_idx];
                    let dst =
                        out_base.add(oc_off.wrapping_add(oy.wrapping_mul(ow).wrapping_add(ox)));
                    if single_pass && uniform[t_idx] {
                        gemm_16x1_splat4(wp0, wp1, col, nz, bias_p, true, dst, out_plane);
                    } else {
                        gemm_16x4_packed_triples(
                            wp0,
                            wp1,
                            col,
                            nz,
                            bias_p,
                            init_from_bias,
                            relu,
                            dst,
                            out_plane,
                        );
                    }
                }
            }
        }

        let mut oc = blocks16.wrapping_mul(16);
        if oc.wrapping_add(8) <= c_out {
            let b8 = oc / 8;
            let wp = p.w_packed_8.as_ptr().add(b8.wrapping_mul(packed8_stride));
            let bias_p = p.b.as_ptr().add(oc);
            let oc_off = oc.wrapping_mul(out_plane);
            for (t_idx, &(oy, ox)) in tiles.iter().enumerate() {
                let col = sc.cols.as_ptr().add(t_idx.wrapping_mul(tile_stride));
                let nz = &sc.nz[t_idx];
                let dst = out_base.add(oc_off.wrapping_add(oy.wrapping_mul(ow).wrapping_add(ox)));
                if single_pass && uniform[t_idx] {
                    gemm_8x1_splat4(wp, col, nz, bias_p, true, dst, out_plane);
                } else {
                    gemm_8x4_packed_triples(
                        wp,
                        col,
                        nz,
                        bias_p,
                        init_from_bias,
                        relu,
                        dst,
                        out_plane,
                    );
                }
            }
            oc = oc.wrapping_add(8);
        }
        if oc.wrapping_add(4) <= c_out {
            let b4 = oc / 4;
            let packed4_stride = k_len.wrapping_mul(4);
            let wp = p.w_packed_4.as_ptr().add(b4.wrapping_mul(packed4_stride));
            let bias_p = p.b.as_ptr().add(oc);
            let oc_off = oc.wrapping_mul(out_plane);
            for (t_idx, &(oy, ox)) in tiles.iter().enumerate() {
                let col = sc.cols.as_ptr().add(t_idx.wrapping_mul(tile_stride));
                let nz = &sc.nz[t_idx];
                let dst = out_base.add(oc_off.wrapping_add(oy.wrapping_mul(ow).wrapping_add(ox)));
                gemm_4x4_packed_triples(wp, col, nz, bias_p, init_from_bias, relu, dst, out_plane);
            }
            oc = oc.wrapping_add(4);
        }
        while oc < c_out {
            let wp = p.w.as_ptr().add(oc.wrapping_mul(k_len));
            let bias = p.b[oc];
            let oc_off = oc.wrapping_mul(out_plane);
            for (t_idx, &(oy, ox)) in tiles.iter().enumerate() {
                let col = sc.cols.as_ptr().add(t_idx.wrapping_mul(tile_stride));
                let nz = &sc.nz[t_idx];
                let dst = out_base.add(oc_off.wrapping_add(oy.wrapping_mul(ow).wrapping_add(ox)));
                gemm_1x4_triples(wp, col, nz, bias, init_from_bias, relu, dst);
            }
            oc = oc.wrapping_add(1);
        }
    }

    #[inline(always)]
    fn choose_blocking(c_in: usize) -> (usize, usize) {
        // Keep active packed `cols` + 16-oc weight panel inside Apple Silicon 128 KiB L1d
        // while avoiding extra K-pass output reloads for every ScanPerceptionNet/PageLayout layer.
        if c_in <= 48 {
            (8, c_in)
        } else {
            (4, c_in)
        }
    }

    pub(super) fn conv2d_3x3_s1_relu_neon(
        src: InputSource<'_>,
        h: usize,
        w: usize,
        p: &ConvParams,
    ) -> Vec<f32> {
        let plane = h.checked_mul(w).expect("conv2d_3x3_s1 plane overflow");
        let c_out = p.c_out;
        let out_len = c_out
            .checked_mul(plane)
            .expect("conv2d_3x3_s1 out_len overflow");
        let k_len = p.c_in.checked_mul(9).expect("conv2d_3x3_s1 k_len overflow");
        let w_len = c_out
            .checked_mul(k_len)
            .expect("conv2d_3x3_s1 weight len overflow");
        assert!(p.w.len() >= w_len && p.b.len() >= c_out);
        match src {
            InputSource::Single(s) => {
                let in_len = p
                    .c_in
                    .checked_mul(plane)
                    .expect("conv2d_3x3_s1 in_len overflow");
                assert!(s.len() >= in_len);
            }
            InputSource::Pair { a, c_a, b } => {
                assert!(c_a <= p.c_in);
                let c_b = p.c_in - c_a;
                assert!(a.len() >= c_a * plane && b.len() >= c_b * plane);
            }
        }

        let mut out = vec![0.0f32; out_len];
        let out_ptr = ChwOutPtr(out.as_mut_ptr());
        let num_4 = w / 4;
        let has_tail = !w.is_multiple_of(4);
        let (strip_cap, kc_chans) = choose_blocking(p.c_in);
        let kc_chans = kc_chans.max(1);
        let tile_stride = kc_chans.wrapping_mul(36); // kc * 9 * 4
        let skip_zeros = p.all_weights_finite;
        let check_uniform = p.c_in <= 32 && kc_chans >= p.c_in;

        // Ensure each parallel band starts on a 128-byte aligned row boundary whenever possible.
        let rows_per_band = if w >= 32 { 1 } else { 2 };
        let num_bands = h.div_ceil(rows_per_band);

        (0..num_bands).into_par_iter().for_each(|band_idx| {
            STRIP_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                sc.ensure(
                    strip_cap.wrapping_mul(tile_stride),
                    kc_chans.wrapping_mul(3),
                );
                let y0 = band_idx.wrapping_mul(rows_per_band);
                let y1 = y0.wrapping_add(rows_per_band).min(h);
                let mut strip_tiles = [(0usize, 0usize); MAX_STRIP_TILES];
                let mut strip_len = 0usize;
                let mut uniform = [false; MAX_STRIP_TILES];

                let mut flush_strip = |tiles: &[(usize, usize)], sc: &mut StripScratch| {
                    let mut ic_start = 0usize;
                    while ic_start < p.c_in {
                        let ic_end = ic_start.wrapping_add(kc_chans).min(p.c_in);
                        pack_s1_strip_4(
                            &src,
                            ic_start,
                            ic_end,
                            h,
                            w,
                            tiles,
                            tile_stride,
                            skip_zeros,
                            check_uniform,
                            sc,
                            &mut uniform,
                        );
                        // SAFETY: tiles are disjoint and belong exclusively to rows `y0..y1`.
                        unsafe {
                            gemm_strip_4_oc_outer(
                                p,
                                tiles,
                                &uniform,
                                sc,
                                tile_stride,
                                k_len,
                                w,
                                out_ptr,
                                plane,
                                ic_start == 0,
                                ic_end == p.c_in,
                            );
                        }
                        ic_start = ic_end;
                    }
                };

                for y in y0..y1 {
                    for t in 0..num_4 {
                        strip_tiles[strip_len] = (y, t.wrapping_mul(4));
                        strip_len = strip_len.wrapping_add(1);
                        if strip_len == strip_cap {
                            flush_strip(&strip_tiles[..strip_len], &mut sc);
                            strip_len = 0;
                        }
                    }
                }
                if strip_len > 0 {
                    flush_strip(&strip_tiles[..strip_len], &mut sc);
                }
                if has_tail {
                    let tail_x = w.wrapping_sub(4);
                    for y in y0..y1 {
                        let tail = [(y, tail_x)];
                        flush_strip(&tail, &mut sc);
                    }
                }
            });
        });
        out
    }

    pub(super) fn conv2d_3x3_s2_relu_neon(
        input: &[f32],
        c_in: usize,
        h: usize,
        w: usize,
        p: &ConvParams,
    ) -> Vec<f32> {
        let oh = h / 2;
        let ow = w / 2;
        let out_plane = oh
            .checked_mul(ow)
            .expect("conv2d_3x3_s2 out_plane overflow");
        let in_plane = h.checked_mul(w).expect("conv2d_3x3_s2 in_plane overflow");
        let c_out = p.c_out;
        let out_len = c_out
            .checked_mul(out_plane)
            .expect("conv2d_3x3_s2 out_len overflow");
        let k_len = c_in.checked_mul(9).expect("conv2d_3x3_s2 k_len overflow");
        let in_len = c_in
            .checked_mul(in_plane)
            .expect("conv2d_3x3_s2 in_len overflow");
        let w_len = c_out
            .checked_mul(k_len)
            .expect("conv2d_3x3_s2 weight len overflow");
        assert!(input.len() >= in_len && p.w.len() >= w_len && p.b.len() >= c_out);

        let mut out = vec![0.0f32; out_len];
        let out_ptr = ChwOutPtr(out.as_mut_ptr());
        let num_4 = ow / 4;
        let has_tail = !ow.is_multiple_of(4);
        let (strip_cap, kc_chans) = choose_blocking(c_in);
        let kc_chans = kc_chans.max(1);
        let tile_stride = kc_chans.wrapping_mul(36);
        let skip_zeros = p.all_weights_finite;
        let check_uniform = c_in <= 32 && kc_chans >= c_in;
        let rows_per_band = if ow >= 32 { 1 } else { 2 };
        let num_bands = oh.div_ceil(rows_per_band);

        (0..num_bands).into_par_iter().for_each(|band_idx| {
            STRIP_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                sc.ensure(
                    strip_cap.wrapping_mul(tile_stride),
                    kc_chans.wrapping_mul(3),
                );
                let y0 = band_idx.wrapping_mul(rows_per_band);
                let y1 = y0.wrapping_add(rows_per_band).min(oh);
                let mut strip_tiles = [(0usize, 0usize); MAX_STRIP_TILES];
                let mut strip_len = 0usize;
                let mut uniform = [false; MAX_STRIP_TILES];

                let mut flush_strip = |tiles: &[(usize, usize)], sc: &mut StripScratch| {
                    let mut ic_start = 0usize;
                    while ic_start < c_in {
                        let ic_end = ic_start.wrapping_add(kc_chans).min(c_in);
                        pack_s2_strip_4(
                            input,
                            ic_start,
                            ic_end,
                            h,
                            w,
                            tiles,
                            tile_stride,
                            skip_zeros,
                            check_uniform,
                            sc,
                            &mut uniform,
                        );
                        // SAFETY: tiles are disjoint and belong exclusively to rows `y0..y1`.
                        unsafe {
                            gemm_strip_4_oc_outer(
                                p,
                                tiles,
                                &uniform,
                                sc,
                                tile_stride,
                                k_len,
                                ow,
                                out_ptr,
                                out_plane,
                                ic_start == 0,
                                ic_end == c_in,
                            );
                        }
                        ic_start = ic_end;
                    }
                };

                for oy in y0..y1 {
                    for t in 0..num_4 {
                        strip_tiles[strip_len] = (oy, t.wrapping_mul(4));
                        strip_len = strip_len.wrapping_add(1);
                        if strip_len == strip_cap {
                            flush_strip(&strip_tiles[..strip_len], &mut sc);
                            strip_len = 0;
                        }
                    }
                }
                if strip_len > 0 {
                    flush_strip(&strip_tiles[..strip_len], &mut sc);
                }
                if has_tail {
                    let tail_x = ow.wrapping_sub(4);
                    for oy in y0..y1 {
                        let tail = [(oy, tail_x)];
                        flush_strip(&tail, &mut sc);
                    }
                }
            });
        });
        out
    }
}

// ============================================================================
// x86_64 AVX2 / WASM SIMD128 / scalar strip-blocked 3x3 kernels
// ============================================================================

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
mod generic_3x3 {
    use super::*;

    const TW_WIDE: usize = 16;

    #[derive(Clone, Copy)]
    struct StripTile {
        oy: usize,
        ox: usize,
        wide: bool,
    }

    #[inline(always)]
    fn plan_row_tiles(ow: usize) -> (usize, usize, bool) {
        let num_16 = ow / 16;
        let rem = ow - num_16 * 16;
        let num_8 = usize::from(rem >= 8);
        let has_tail_8 = !ow.is_multiple_of(8);
        (num_16, num_8, has_tail_8)
    }

    #[inline(always)]
    fn pack_s1_row_generic_nz<const TW: usize>(
        src_row: &[f32],
        x_start: usize,
        at_left: bool,
        at_right: bool,
        skip_zeros: bool,
        dst: &mut [f32],
    ) -> bool {
        let w = src_row.len();
        let win_lo = x_start.saturating_sub(1);
        let win_hi = x_start.wrapping_add(TW + 1).min(w);
        if skip_zeros && !slice_has_nonzero(&src_row[win_lo..win_hi]) {
            return false;
        }
        pack_s1_row::<TW>(src_row, x_start, at_left, at_right, dst);
        true
    }

    #[inline(always)]
    fn pack_s2_row_generic_nz<const TW: usize>(
        src_row: &[f32],
        ix_start: usize,
        interior_x: bool,
        skip_zeros: bool,
        dst: &mut [f32],
    ) -> bool {
        let w = src_row.len();
        let win_lo = ix_start.saturating_sub(1);
        let win_hi = ix_start.wrapping_add(TW * 2).min(w);
        if skip_zeros && !slice_has_nonzero(&src_row[win_lo..win_hi]) {
            return false;
        }
        pack_s2_row::<TW>(src_row, ix_start, interior_x, dst);
        true
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn pack_s1_tile_into(
        src: &InputSource<'_>,
        ic_start: usize,
        ic_end: usize,
        h: usize,
        w: usize,
        y: usize,
        x_start: usize,
        wide: bool,
        skip_zeros: bool,
        col: &mut [f32],
        nz_bases: &mut Vec<u32>,
    ) {
        nz_bases.clear();
        let plane = h.wrapping_mul(w);
        let tw = if wide { TW_WIDE } else { 8 };
        let triple = tw.wrapping_mul(3);
        let has_top = y > 0;
        let has_bot = y.wrapping_add(1) < h;
        let at_left = x_start == 0;
        let at_right = x_start.wrapping_add(tw) == w;
        let mut dst_off = 0usize;

        macro_rules! pack_one_row {
            ($row:expr, $k_val:expr) => {{
                let wrote = if wide {
                    pack_s1_row_generic_nz::<TW_WIDE>(
                        $row,
                        x_start,
                        at_left,
                        at_right,
                        skip_zeros,
                        &mut col[dst_off..dst_off.wrapping_add(triple)],
                    )
                } else {
                    pack_s1_row_generic_nz::<8>(
                        $row,
                        x_start,
                        at_left,
                        at_right,
                        skip_zeros,
                        &mut col[dst_off..dst_off.wrapping_add(triple)],
                    )
                };
                if wrote {
                    nz_bases.push($k_val as u32);
                    dst_off = dst_off.wrapping_add(triple);
                }
            }};
        }

        for ic in ic_start..ic_end {
            let in_c = src.channel_plane(ic, plane);
            let base_k = ic.wrapping_mul(9);
            if has_top {
                let r_off = y.wrapping_sub(1).wrapping_mul(w);
                pack_one_row!(&in_c[r_off..r_off.wrapping_add(w)], base_k);
            } else if !skip_zeros {
                col[dst_off..dst_off.wrapping_add(triple)].fill(0.0);
                nz_bases.push(base_k as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
            {
                let r_off = y.wrapping_mul(w);
                pack_one_row!(&in_c[r_off..r_off.wrapping_add(w)], base_k.wrapping_add(3));
            }
            if has_bot {
                let r_off = y.wrapping_add(1).wrapping_mul(w);
                pack_one_row!(&in_c[r_off..r_off.wrapping_add(w)], base_k.wrapping_add(6));
            } else if !skip_zeros {
                col[dst_off..dst_off.wrapping_add(triple)].fill(0.0);
                nz_bases.push(base_k.wrapping_add(6) as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn pack_s2_tile_into(
        input: &[f32],
        ic_start: usize,
        ic_end: usize,
        h: usize,
        w: usize,
        oy: usize,
        ox_start: usize,
        wide: bool,
        skip_zeros: bool,
        col: &mut [f32],
        nz_bases: &mut Vec<u32>,
    ) {
        nz_bases.clear();
        let in_plane = h.wrapping_mul(w);
        let tw = if wide { TW_WIDE } else { 8 };
        let triple = tw.wrapping_mul(3);
        let has_top = oy > 0;
        let has_bot = oy.wrapping_mul(2).wrapping_add(1) < h;
        let ix_start = ox_start.wrapping_mul(2);
        let interior_x =
            ix_start > 0 && ix_start.wrapping_add(tw.wrapping_mul(2)).wrapping_sub(1) < w;
        let mut dst_off = 0usize;

        macro_rules! pack_one_row {
            ($row:expr, $k_val:expr) => {{
                let wrote = if wide {
                    pack_s2_row_generic_nz::<TW_WIDE>(
                        $row,
                        ix_start,
                        interior_x,
                        skip_zeros,
                        &mut col[dst_off..dst_off.wrapping_add(triple)],
                    )
                } else {
                    pack_s2_row_generic_nz::<8>(
                        $row,
                        ix_start,
                        interior_x,
                        skip_zeros,
                        &mut col[dst_off..dst_off.wrapping_add(triple)],
                    )
                };
                if wrote {
                    nz_bases.push($k_val as u32);
                    dst_off = dst_off.wrapping_add(triple);
                }
            }};
        }

        for ic in ic_start..ic_end {
            let in_c = &input[ic.wrapping_mul(in_plane)..ic.wrapping_add(1).wrapping_mul(in_plane)];
            let base_k = ic.wrapping_mul(9);
            if has_top {
                let r_off = oy.wrapping_mul(2).wrapping_sub(1).wrapping_mul(w);
                pack_one_row!(&in_c[r_off..r_off.wrapping_add(w)], base_k);
            } else if !skip_zeros {
                col[dst_off..dst_off.wrapping_add(triple)].fill(0.0);
                nz_bases.push(base_k as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
            {
                let r_off = oy.wrapping_mul(2).wrapping_mul(w);
                pack_one_row!(&in_c[r_off..r_off.wrapping_add(w)], base_k.wrapping_add(3));
            }
            if has_bot {
                let r_off = oy.wrapping_mul(2).wrapping_add(1).wrapping_mul(w);
                pack_one_row!(&in_c[r_off..r_off.wrapping_add(w)], base_k.wrapping_add(6));
            } else if !skip_zeros {
                col[dst_off..dst_off.wrapping_add(triple)].fill(0.0);
                nz_bases.push(base_k.wrapping_add(6) as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn gemm_strip_oc_outer(
        p: &ConvParams,
        tiles: &[StripTile],
        scratch: &StripScratch,
        tile_stride: usize,
        k_len: usize,
        ow: usize,
        out_ptr: ChwOutPtr,
        out_plane: usize,
        init_from_bias: bool,
        relu: bool,
    ) {
        let c_out = p.c_out;
        let out_base = out_ptr.as_ptr();
        let blocks4 = c_out / 4;
        let packed4_stride = k_len.wrapping_mul(4);
        for b in 0..blocks4 {
            let oc = b.wrapping_mul(4);
            let wp = &p.w_packed_4
                [b.wrapping_mul(packed4_stride)..b.wrapping_add(1).wrapping_mul(packed4_stride)];
            let bias = [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]];
            let oc_off = oc.wrapping_mul(out_plane);
            for (t_idx, tile) in tiles.iter().enumerate() {
                let col = &scratch.cols[t_idx.wrapping_mul(tile_stride)
                    ..t_idx.wrapping_add(1).wrapping_mul(tile_stride)];
                let nz = &scratch.nz[t_idx];
                let p0 = out_base
                    .add(oc_off.wrapping_add(tile.oy.wrapping_mul(ow).wrapping_add(tile.ox)));
                let p1 = p0.add(out_plane);
                let p2 = p1.add(out_plane);
                let p3 = p2.add(out_plane);
                if tile.wide {
                    gemm_4x16_packed_triples(
                        wp,
                        col,
                        nz,
                        k_len,
                        bias,
                        init_from_bias,
                        relu,
                        std::slice::from_raw_parts_mut(p0, 16),
                        std::slice::from_raw_parts_mut(p1, 16),
                        std::slice::from_raw_parts_mut(p2, 16),
                        std::slice::from_raw_parts_mut(p3, 16),
                    );
                } else {
                    gemm_4x8_packed_triples(
                        wp,
                        col,
                        nz,
                        k_len,
                        bias,
                        init_from_bias,
                        relu,
                        std::slice::from_raw_parts_mut(p0, 8),
                        std::slice::from_raw_parts_mut(p1, 8),
                        std::slice::from_raw_parts_mut(p2, 8),
                        std::slice::from_raw_parts_mut(p3, 8),
                    );
                }
            }
        }
        for oc in blocks4.wrapping_mul(4)..c_out {
            let wk = &p.w[oc.wrapping_mul(k_len)..oc.wrapping_add(1).wrapping_mul(k_len)];
            let oc_off = oc.wrapping_mul(out_plane);
            for (t_idx, tile) in tiles.iter().enumerate() {
                let col = &scratch.cols[t_idx.wrapping_mul(tile_stride)
                    ..t_idx.wrapping_add(1).wrapping_mul(tile_stride)];
                let nz = &scratch.nz[t_idx];
                let p0 = out_base
                    .add(oc_off.wrapping_add(tile.oy.wrapping_mul(ow).wrapping_add(tile.ox)));
                if tile.wide {
                    gemm_1x16_triples(
                        wk,
                        col,
                        nz,
                        p.b[oc],
                        init_from_bias,
                        relu,
                        std::slice::from_raw_parts_mut(p0, 16),
                    );
                } else {
                    gemm_1x8_triples(
                        wk,
                        col,
                        nz,
                        p.b[oc],
                        init_from_bias,
                        relu,
                        std::slice::from_raw_parts_mut(p0, 8),
                    );
                }
            }
        }
    }

    #[inline(always)]
    fn choose_blocking(c_in: usize) -> (usize, usize) {
        if c_in <= 48 {
            (4, c_in)
        } else if c_in <= 128 {
            (2, c_in)
        } else {
            (2, 96)
        }
    }

    pub(super) fn conv2d_3x3_s1_relu_generic(
        src: InputSource<'_>,
        h: usize,
        w: usize,
        p: &ConvParams,
    ) -> Vec<f32> {
        let plane = h.checked_mul(w).expect("conv2d_3x3_s1 plane overflow");
        let c_out = p.c_out;
        let out_len = c_out
            .checked_mul(plane)
            .expect("conv2d_3x3_s1 out_len overflow");
        let k_len = p.c_in.checked_mul(9).expect("conv2d_3x3_s1 k_len overflow");
        let w_len = c_out
            .checked_mul(k_len)
            .expect("conv2d_3x3_s1 weight len overflow");
        assert!(p.w.len() >= w_len && p.b.len() >= c_out);
        match src {
            InputSource::Single(s) => {
                let in_len = p
                    .c_in
                    .checked_mul(plane)
                    .expect("conv2d_3x3_s1 in_len overflow");
                assert!(s.len() >= in_len);
            }
            InputSource::Pair { a, c_a, b } => {
                assert!(c_a <= p.c_in);
                let c_b = p.c_in - c_a;
                assert!(a.len() >= c_a * plane && b.len() >= c_b * plane);
            }
        }

        let mut out = vec![0.0f32; out_len];
        let out_ptr = ChwOutPtr(out.as_mut_ptr());
        let (num_wide, num_8, has_tail_8) = plan_row_tiles(w);
        let (strip_cap, kc_chans) = choose_blocking(p.c_in);
        let kc_chans = kc_chans.max(1);
        let tile_stride = kc_chans.wrapping_mul(9 * TW_WIDE);
        let skip_zeros = p.all_weights_finite;
        let rows_per_band = if num_wide + num_8 >= 2 { 1 } else { 2 };
        let num_bands = h.div_ceil(rows_per_band);

        (0..num_bands).into_par_iter().for_each(|band_idx| {
            STRIP_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                sc.ensure(
                    strip_cap.wrapping_mul(tile_stride),
                    kc_chans.wrapping_mul(3),
                );
                let y0 = band_idx.wrapping_mul(rows_per_band);
                let y1 = y0.wrapping_add(rows_per_band).min(h);
                let mut strip_tiles = [StripTile {
                    oy: 0,
                    ox: 0,
                    wide: true,
                }; MAX_STRIP_TILES];
                let mut strip_len = 0usize;

                let flush_strip = |tiles: &[StripTile], sc: &mut StripScratch| {
                    let mut ic_start = 0usize;
                    while ic_start < p.c_in {
                        let ic_end = ic_start.wrapping_add(kc_chans).min(p.c_in);
                        for (t_idx, tile) in tiles.iter().enumerate() {
                            let col = &mut sc.cols[t_idx.wrapping_mul(tile_stride)
                                ..t_idx.wrapping_add(1).wrapping_mul(tile_stride)];
                            pack_s1_tile_into(
                                &src,
                                ic_start,
                                ic_end,
                                h,
                                w,
                                tile.oy,
                                tile.ox,
                                tile.wide,
                                skip_zeros,
                                col,
                                &mut sc.nz[t_idx],
                            );
                        }
                        unsafe {
                            gemm_strip_oc_outer(
                                p,
                                tiles,
                                sc,
                                tile_stride,
                                k_len,
                                w,
                                out_ptr,
                                plane,
                                ic_start == 0,
                                ic_end == p.c_in,
                            );
                        }
                        ic_start = ic_end;
                    }
                };

                for y in y0..y1 {
                    for t in 0..num_wide {
                        strip_tiles[strip_len] = StripTile {
                            oy: y,
                            ox: t.wrapping_mul(TW_WIDE),
                            wide: true,
                        };
                        strip_len = strip_len.wrapping_add(1);
                        if strip_len == strip_cap {
                            flush_strip(&strip_tiles[..strip_len], &mut sc);
                            strip_len = 0;
                        }
                    }
                    for t in 0..num_8 {
                        strip_tiles[strip_len] = StripTile {
                            oy: y,
                            ox: num_wide
                                .wrapping_mul(TW_WIDE)
                                .wrapping_add(t.wrapping_mul(8)),
                            wide: false,
                        };
                        strip_len = strip_len.wrapping_add(1);
                        if strip_len == strip_cap {
                            flush_strip(&strip_tiles[..strip_len], &mut sc);
                            strip_len = 0;
                        }
                    }
                }
                if strip_len > 0 {
                    flush_strip(&strip_tiles[..strip_len], &mut sc);
                }
                if has_tail_8 {
                    let tail_x = w.wrapping_sub(8);
                    for y in y0..y1 {
                        let tail = [StripTile {
                            oy: y,
                            ox: tail_x,
                            wide: false,
                        }];
                        flush_strip(&tail, &mut sc);
                    }
                }
            });
        });
        out
    }

    pub(super) fn conv2d_3x3_s2_relu_generic(
        input: &[f32],
        c_in: usize,
        h: usize,
        w: usize,
        p: &ConvParams,
    ) -> Vec<f32> {
        let oh = h / 2;
        let ow = w / 2;
        let out_plane = oh
            .checked_mul(ow)
            .expect("conv2d_3x3_s2 out_plane overflow");
        let in_plane = h.checked_mul(w).expect("conv2d_3x3_s2 in_plane overflow");
        let c_out = p.c_out;
        let out_len = c_out
            .checked_mul(out_plane)
            .expect("conv2d_3x3_s2 out_len overflow");
        let k_len = c_in.checked_mul(9).expect("conv2d_3x3_s2 k_len overflow");
        let in_len = c_in
            .checked_mul(in_plane)
            .expect("conv2d_3x3_s2 in_len overflow");
        let w_len = c_out
            .checked_mul(k_len)
            .expect("conv2d_3x3_s2 weight len overflow");
        assert!(input.len() >= in_len && p.w.len() >= w_len && p.b.len() >= c_out);

        let mut out = vec![0.0f32; out_len];
        let out_ptr = ChwOutPtr(out.as_mut_ptr());
        let (num_wide, num_8, has_tail_8) = plan_row_tiles(ow);
        let (strip_cap, kc_chans) = choose_blocking(c_in);
        let kc_chans = kc_chans.max(1);
        let tile_stride = kc_chans.wrapping_mul(9 * TW_WIDE);
        let skip_zeros = p.all_weights_finite;
        let rows_per_band = if num_wide + num_8 >= 2 { 1 } else { 2 };
        let num_bands = oh.div_ceil(rows_per_band);

        (0..num_bands).into_par_iter().for_each(|band_idx| {
            STRIP_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                sc.ensure(
                    strip_cap.wrapping_mul(tile_stride),
                    kc_chans.wrapping_mul(3),
                );
                let y0 = band_idx.wrapping_mul(rows_per_band);
                let y1 = y0.wrapping_add(rows_per_band).min(oh);
                let mut strip_tiles = [StripTile {
                    oy: 0,
                    ox: 0,
                    wide: true,
                }; MAX_STRIP_TILES];
                let mut strip_len = 0usize;

                let flush_strip = |tiles: &[StripTile], sc: &mut StripScratch| {
                    let mut ic_start = 0usize;
                    while ic_start < c_in {
                        let ic_end = ic_start.wrapping_add(kc_chans).min(c_in);
                        for (t_idx, tile) in tiles.iter().enumerate() {
                            let col = &mut sc.cols[t_idx.wrapping_mul(tile_stride)
                                ..t_idx.wrapping_add(1).wrapping_mul(tile_stride)];
                            pack_s2_tile_into(
                                input,
                                ic_start,
                                ic_end,
                                h,
                                w,
                                tile.oy,
                                tile.ox,
                                tile.wide,
                                skip_zeros,
                                col,
                                &mut sc.nz[t_idx],
                            );
                        }
                        unsafe {
                            gemm_strip_oc_outer(
                                p,
                                tiles,
                                sc,
                                tile_stride,
                                k_len,
                                ow,
                                out_ptr,
                                out_plane,
                                ic_start == 0,
                                ic_end == c_in,
                            );
                        }
                        ic_start = ic_end;
                    }
                };

                for oy in y0..y1 {
                    for t in 0..num_wide {
                        strip_tiles[strip_len] = StripTile {
                            oy,
                            ox: t.wrapping_mul(TW_WIDE),
                            wide: true,
                        };
                        strip_len = strip_len.wrapping_add(1);
                        if strip_len == strip_cap {
                            flush_strip(&strip_tiles[..strip_len], &mut sc);
                            strip_len = 0;
                        }
                    }
                    for t in 0..num_8 {
                        strip_tiles[strip_len] = StripTile {
                            oy,
                            ox: num_wide
                                .wrapping_mul(TW_WIDE)
                                .wrapping_add(t.wrapping_mul(8)),
                            wide: false,
                        };
                        strip_len = strip_len.wrapping_add(1);
                        if strip_len == strip_cap {
                            flush_strip(&strip_tiles[..strip_len], &mut sc);
                            strip_len = 0;
                        }
                    }
                }
                if strip_len > 0 {
                    flush_strip(&strip_tiles[..strip_len], &mut sc);
                }
                if has_tail_8 {
                    let tail_x = ow.wrapping_sub(8);
                    for oy in y0..y1 {
                        let tail = [StripTile {
                            oy,
                            ox: tail_x,
                            wide: false,
                        }];
                        flush_strip(&tail, &mut sc);
                    }
                }
            });
        });
        out
    }
}

/// Strip-blocked `conv2d_3x3_s1_relu` for `w >= 8`, supporting either a single
/// contiguous CHW input or a split `(a, b)` channel pair (for zero-copy `dec_stage`).
pub(crate) fn conv2d_3x3_s1_relu_strip(
    src: InputSource<'_>,
    h: usize,
    w: usize,
    p: &ConvParams,
) -> Vec<f32> {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        neon_3x3::conv2d_3x3_s1_relu_neon(src, h, w, p)
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        generic_3x3::conv2d_3x3_s1_relu_generic(src, h, w, p)
    }
}

/// Strip-blocked `conv2d_3x3_s2_relu` for `ow >= 8`.
pub(crate) fn conv2d_3x3_s2_relu_strip(
    input: &[f32],
    c_in: usize,
    h: usize,
    w: usize,
    p: &ConvParams,
) -> Vec<f32> {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        neon_3x3::conv2d_3x3_s2_relu_neon(input, c_in, h, w, p)
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        generic_3x3::conv2d_3x3_s2_relu_generic(input, c_in, h, w, p)
    }
}

// ============================================================================
// Cache-line-aligned strip-packed 1x1 convolution (+ fused residual & ReLU)
// ============================================================================

/// NEON 8-oc x 12-px 1x1 GEMM on a contiguous L1d-resident `[nz_len, strip_w]` panel,
/// optionally adding `residual` and applying `ReLU` directly in registers before store.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn conv1x1_panel_8x12_neon(
    panel: &[f32],
    panel_stride: usize,
    sub_off: usize,
    nz_ics: &[u32],
    w_packed_8: &[f32],
    bias: [f32; 8],
    relu: bool,
    res_base: Option<*const f32>,
    out_base: *mut f32,
    plane: usize,
) {
    use core::arch::aarch64::{
        vaddq_f32, vdupq_n_f32, vld1q_f32, vmaxq_f32, vmulq_laneq_f32, vst1q_f32,
    };
    let mut a0_0 = vdupq_n_f32(bias[0]);
    let mut a0_1 = a0_0;
    let mut a0_2 = a0_0;
    let mut a1_0 = vdupq_n_f32(bias[1]);
    let mut a1_1 = a1_0;
    let mut a1_2 = a1_0;
    let mut a2_0 = vdupq_n_f32(bias[2]);
    let mut a2_1 = a2_0;
    let mut a2_2 = a2_0;
    let mut a3_0 = vdupq_n_f32(bias[3]);
    let mut a3_1 = a3_0;
    let mut a3_2 = a3_0;
    let mut a4_0 = vdupq_n_f32(bias[4]);
    let mut a4_1 = a4_0;
    let mut a4_2 = a4_0;
    let mut a5_0 = vdupq_n_f32(bias[5]);
    let mut a5_1 = a5_0;
    let mut a5_2 = a5_0;
    let mut a6_0 = vdupq_n_f32(bias[6]);
    let mut a6_1 = a6_0;
    let mut a6_2 = a6_0;
    let mut a7_0 = vdupq_n_f32(bias[7]);
    let mut a7_1 = a7_0;
    let mut a7_2 = a7_0;

    let mut pp = panel.as_ptr().add(sub_off);
    let wp = w_packed_8.as_ptr();
    for &ic_u32 in nz_ics {
        let v0 = vld1q_f32(pp);
        let v1 = vld1q_f32(pp.add(4));
        let v2 = vld1q_f32(pp.add(8));
        pp = pp.add(panel_stride);
        let w_ptr = wp.add((ic_u32 as usize).wrapping_mul(8));
        let ww0 = vld1q_f32(w_ptr);
        a0_0 = vaddq_f32(a0_0, vmulq_laneq_f32::<0>(v0, ww0));
        a0_1 = vaddq_f32(a0_1, vmulq_laneq_f32::<0>(v1, ww0));
        a0_2 = vaddq_f32(a0_2, vmulq_laneq_f32::<0>(v2, ww0));
        a1_0 = vaddq_f32(a1_0, vmulq_laneq_f32::<1>(v0, ww0));
        a1_1 = vaddq_f32(a1_1, vmulq_laneq_f32::<1>(v1, ww0));
        a1_2 = vaddq_f32(a1_2, vmulq_laneq_f32::<1>(v2, ww0));
        a2_0 = vaddq_f32(a2_0, vmulq_laneq_f32::<2>(v0, ww0));
        a2_1 = vaddq_f32(a2_1, vmulq_laneq_f32::<2>(v1, ww0));
        a2_2 = vaddq_f32(a2_2, vmulq_laneq_f32::<2>(v2, ww0));
        a3_0 = vaddq_f32(a3_0, vmulq_laneq_f32::<3>(v0, ww0));
        a3_1 = vaddq_f32(a3_1, vmulq_laneq_f32::<3>(v1, ww0));
        a3_2 = vaddq_f32(a3_2, vmulq_laneq_f32::<3>(v2, ww0));
        let ww1 = vld1q_f32(w_ptr.add(4));
        a4_0 = vaddq_f32(a4_0, vmulq_laneq_f32::<0>(v0, ww1));
        a4_1 = vaddq_f32(a4_1, vmulq_laneq_f32::<0>(v1, ww1));
        a4_2 = vaddq_f32(a4_2, vmulq_laneq_f32::<0>(v2, ww1));
        a5_0 = vaddq_f32(a5_0, vmulq_laneq_f32::<1>(v0, ww1));
        a5_1 = vaddq_f32(a5_1, vmulq_laneq_f32::<1>(v1, ww1));
        a5_2 = vaddq_f32(a5_2, vmulq_laneq_f32::<1>(v2, ww1));
        a6_0 = vaddq_f32(a6_0, vmulq_laneq_f32::<2>(v0, ww1));
        a6_1 = vaddq_f32(a6_1, vmulq_laneq_f32::<2>(v1, ww1));
        a6_2 = vaddq_f32(a6_2, vmulq_laneq_f32::<2>(v2, ww1));
        a7_0 = vaddq_f32(a7_0, vmulq_laneq_f32::<3>(v0, ww1));
        a7_1 = vaddq_f32(a7_1, vmulq_laneq_f32::<3>(v1, ww1));
        a7_2 = vaddq_f32(a7_2, vmulq_laneq_f32::<3>(v2, ww1));
    }

    if let Some(mut r) = res_base {
        macro_rules! add_res {
            ($x0:ident, $x1:ident, $x2:ident) => {{
                $x0 = vaddq_f32($x0, vld1q_f32(r));
                $x1 = vaddq_f32($x1, vld1q_f32(r.add(4)));
                $x2 = vaddq_f32($x2, vld1q_f32(r.add(8)));
            }};
        }
        add_res!(a0_0, a0_1, a0_2);
        r = r.add(plane);
        add_res!(a1_0, a1_1, a1_2);
        r = r.add(plane);
        add_res!(a2_0, a2_1, a2_2);
        r = r.add(plane);
        add_res!(a3_0, a3_1, a3_2);
        r = r.add(plane);
        add_res!(a4_0, a4_1, a4_2);
        r = r.add(plane);
        add_res!(a5_0, a5_1, a5_2);
        r = r.add(plane);
        add_res!(a6_0, a6_1, a6_2);
        r = r.add(plane);
        add_res!(a7_0, a7_1, a7_2);
    }

    if relu {
        let z = vdupq_n_f32(0.0);
        a0_0 = vmaxq_f32(a0_0, z);
        a0_1 = vmaxq_f32(a0_1, z);
        a0_2 = vmaxq_f32(a0_2, z);
        a1_0 = vmaxq_f32(a1_0, z);
        a1_1 = vmaxq_f32(a1_1, z);
        a1_2 = vmaxq_f32(a1_2, z);
        a2_0 = vmaxq_f32(a2_0, z);
        a2_1 = vmaxq_f32(a2_1, z);
        a2_2 = vmaxq_f32(a2_2, z);
        a3_0 = vmaxq_f32(a3_0, z);
        a3_1 = vmaxq_f32(a3_1, z);
        a3_2 = vmaxq_f32(a3_2, z);
        a4_0 = vmaxq_f32(a4_0, z);
        a4_1 = vmaxq_f32(a4_1, z);
        a4_2 = vmaxq_f32(a4_2, z);
        a5_0 = vmaxq_f32(a5_0, z);
        a5_1 = vmaxq_f32(a5_1, z);
        a5_2 = vmaxq_f32(a5_2, z);
        a6_0 = vmaxq_f32(a6_0, z);
        a6_1 = vmaxq_f32(a6_1, z);
        a6_2 = vmaxq_f32(a6_2, z);
        a7_0 = vmaxq_f32(a7_0, z);
        a7_1 = vmaxq_f32(a7_1, z);
        a7_2 = vmaxq_f32(a7_2, z);
    }

    let mut d = out_base;
    macro_rules! store_ch {
        ($x0:ident, $x1:ident, $x2:ident) => {{
            vst1q_f32(d, $x0);
            vst1q_f32(d.add(4), $x1);
            vst1q_f32(d.add(8), $x2);
        }};
    }
    store_ch!(a0_0, a0_1, a0_2);
    d = d.add(plane);
    store_ch!(a1_0, a1_1, a1_2);
    d = d.add(plane);
    store_ch!(a2_0, a2_1, a2_2);
    d = d.add(plane);
    store_ch!(a3_0, a3_1, a3_2);
    d = d.add(plane);
    store_ch!(a4_0, a4_1, a4_2);
    d = d.add(plane);
    store_ch!(a5_0, a5_1, a5_2);
    d = d.add(plane);
    store_ch!(a6_0, a6_1, a6_2);
    d = d.add(plane);
    store_ch!(a7_0, a7_1, a7_2);
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn conv1x1_panel_8x8_avx2(
    panel: &[f32],
    panel_stride: usize,
    sub_off: usize,
    nz_ics: &[u32],
    w_packed_8: &[f32],
    bias: [f32; 8],
    relu: bool,
    res_base: Option<*const f32>,
    out_base: *mut f32,
    plane: usize,
) {
    use core::arch::x86_64::{
        _mm256_add_ps, _mm256_loadu_ps, _mm256_max_ps, _mm256_mul_ps, _mm256_set1_ps,
        _mm256_setzero_ps, _mm256_storeu_ps,
    };
    let mut a0 = _mm256_set1_ps(bias[0]);
    let mut a1 = _mm256_set1_ps(bias[1]);
    let mut a2 = _mm256_set1_ps(bias[2]);
    let mut a3 = _mm256_set1_ps(bias[3]);
    let mut a4 = _mm256_set1_ps(bias[4]);
    let mut a5 = _mm256_set1_ps(bias[5]);
    let mut a6 = _mm256_set1_ps(bias[6]);
    let mut a7 = _mm256_set1_ps(bias[7]);
    let mut pp = panel.as_ptr().add(sub_off);
    let wp = w_packed_8.as_ptr();
    for &ic_u32 in nz_ics {
        let v = _mm256_loadu_ps(pp);
        pp = pp.add(panel_stride);
        let w_ptr = wp.add((ic_u32 as usize).wrapping_mul(8));
        a0 = _mm256_add_ps(a0, _mm256_mul_ps(_mm256_set1_ps(*w_ptr), v));
        a1 = _mm256_add_ps(a1, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(1)), v));
        a2 = _mm256_add_ps(a2, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(2)), v));
        a3 = _mm256_add_ps(a3, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(3)), v));
        a4 = _mm256_add_ps(a4, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(4)), v));
        a5 = _mm256_add_ps(a5, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(5)), v));
        a6 = _mm256_add_ps(a6, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(6)), v));
        a7 = _mm256_add_ps(a7, _mm256_mul_ps(_mm256_set1_ps(*w_ptr.add(7)), v));
    }
    if let Some(mut r) = res_base {
        a0 = _mm256_add_ps(a0, _mm256_loadu_ps(r));
        r = r.add(plane);
        a1 = _mm256_add_ps(a1, _mm256_loadu_ps(r));
        r = r.add(plane);
        a2 = _mm256_add_ps(a2, _mm256_loadu_ps(r));
        r = r.add(plane);
        a3 = _mm256_add_ps(a3, _mm256_loadu_ps(r));
        r = r.add(plane);
        a4 = _mm256_add_ps(a4, _mm256_loadu_ps(r));
        r = r.add(plane);
        a5 = _mm256_add_ps(a5, _mm256_loadu_ps(r));
        r = r.add(plane);
        a6 = _mm256_add_ps(a6, _mm256_loadu_ps(r));
        r = r.add(plane);
        a7 = _mm256_add_ps(a7, _mm256_loadu_ps(r));
    }
    if relu {
        let z = _mm256_setzero_ps();
        a0 = _mm256_max_ps(a0, z);
        a1 = _mm256_max_ps(a1, z);
        a2 = _mm256_max_ps(a2, z);
        a3 = _mm256_max_ps(a3, z);
        a4 = _mm256_max_ps(a4, z);
        a5 = _mm256_max_ps(a5, z);
        a6 = _mm256_max_ps(a6, z);
        a7 = _mm256_max_ps(a7, z);
    }
    let mut d = out_base;
    _mm256_storeu_ps(d, a0);
    d = d.add(plane);
    _mm256_storeu_ps(d, a1);
    d = d.add(plane);
    _mm256_storeu_ps(d, a2);
    d = d.add(plane);
    _mm256_storeu_ps(d, a3);
    d = d.add(plane);
    _mm256_storeu_ps(d, a4);
    d = d.add(plane);
    _mm256_storeu_ps(d, a5);
    d = d.add(plane);
    _mm256_storeu_ps(d, a6);
    d = d.add(plane);
    _mm256_storeu_ps(d, a7);
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn conv1x1_panel_8x8(
    panel: &[f32],
    panel_stride: usize,
    sub_off: usize,
    nz_ics: &[u32],
    w_packed_8: &[f32],
    bias: [f32; 8],
    relu: bool,
    res_base: Option<*const f32>,
    out_base: *mut f32,
    plane: usize,
) {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddq_f32, vdupq_n_f32, vld1q_f32, vmaxq_f32, vmulq_laneq_f32, vst1q_f32,
        };
        let mut a0_l = vdupq_n_f32(bias[0]);
        let mut a0_h = a0_l;
        let mut a1_l = vdupq_n_f32(bias[1]);
        let mut a1_h = a1_l;
        let mut a2_l = vdupq_n_f32(bias[2]);
        let mut a2_h = a2_l;
        let mut a3_l = vdupq_n_f32(bias[3]);
        let mut a3_h = a3_l;
        let mut a4_l = vdupq_n_f32(bias[4]);
        let mut a4_h = a4_l;
        let mut a5_l = vdupq_n_f32(bias[5]);
        let mut a5_h = a5_l;
        let mut a6_l = vdupq_n_f32(bias[6]);
        let mut a6_h = a6_l;
        let mut a7_l = vdupq_n_f32(bias[7]);
        let mut a7_h = a7_l;
        let mut pp = panel.as_ptr().add(sub_off);
        let wp = w_packed_8.as_ptr();
        for &ic_u32 in nz_ics {
            let vl = vld1q_f32(pp);
            let vh = vld1q_f32(pp.add(4));
            pp = pp.add(panel_stride);
            let w_ptr = wp.add((ic_u32 as usize).wrapping_mul(8));
            let ww0 = vld1q_f32(w_ptr);
            a0_l = vaddq_f32(a0_l, vmulq_laneq_f32::<0>(vl, ww0));
            a0_h = vaddq_f32(a0_h, vmulq_laneq_f32::<0>(vh, ww0));
            a1_l = vaddq_f32(a1_l, vmulq_laneq_f32::<1>(vl, ww0));
            a1_h = vaddq_f32(a1_h, vmulq_laneq_f32::<1>(vh, ww0));
            a2_l = vaddq_f32(a2_l, vmulq_laneq_f32::<2>(vl, ww0));
            a2_h = vaddq_f32(a2_h, vmulq_laneq_f32::<2>(vh, ww0));
            a3_l = vaddq_f32(a3_l, vmulq_laneq_f32::<3>(vl, ww0));
            a3_h = vaddq_f32(a3_h, vmulq_laneq_f32::<3>(vh, ww0));
            let ww1 = vld1q_f32(w_ptr.add(4));
            a4_l = vaddq_f32(a4_l, vmulq_laneq_f32::<0>(vl, ww1));
            a4_h = vaddq_f32(a4_h, vmulq_laneq_f32::<0>(vh, ww1));
            a5_l = vaddq_f32(a5_l, vmulq_laneq_f32::<1>(vl, ww1));
            a5_h = vaddq_f32(a5_h, vmulq_laneq_f32::<1>(vh, ww1));
            a6_l = vaddq_f32(a6_l, vmulq_laneq_f32::<2>(vl, ww1));
            a6_h = vaddq_f32(a6_h, vmulq_laneq_f32::<2>(vh, ww1));
            a7_l = vaddq_f32(a7_l, vmulq_laneq_f32::<3>(vl, ww1));
            a7_h = vaddq_f32(a7_h, vmulq_laneq_f32::<3>(vh, ww1));
        }
        if let Some(mut r) = res_base {
            macro_rules! add_r {
                ($l:ident, $h:ident) => {{
                    $l = vaddq_f32($l, vld1q_f32(r));
                    $h = vaddq_f32($h, vld1q_f32(r.add(4)));
                }};
            }
            add_r!(a0_l, a0_h);
            r = r.add(plane);
            add_r!(a1_l, a1_h);
            r = r.add(plane);
            add_r!(a2_l, a2_h);
            r = r.add(plane);
            add_r!(a3_l, a3_h);
            r = r.add(plane);
            add_r!(a4_l, a4_h);
            r = r.add(plane);
            add_r!(a5_l, a5_h);
            r = r.add(plane);
            add_r!(a6_l, a6_h);
            r = r.add(plane);
            add_r!(a7_l, a7_h);
        }
        if relu {
            let z = vdupq_n_f32(0.0);
            a0_l = vmaxq_f32(a0_l, z);
            a0_h = vmaxq_f32(a0_h, z);
            a1_l = vmaxq_f32(a1_l, z);
            a1_h = vmaxq_f32(a1_h, z);
            a2_l = vmaxq_f32(a2_l, z);
            a2_h = vmaxq_f32(a2_h, z);
            a3_l = vmaxq_f32(a3_l, z);
            a3_h = vmaxq_f32(a3_h, z);
            a4_l = vmaxq_f32(a4_l, z);
            a4_h = vmaxq_f32(a4_h, z);
            a5_l = vmaxq_f32(a5_l, z);
            a5_h = vmaxq_f32(a5_h, z);
            a6_l = vmaxq_f32(a6_l, z);
            a6_h = vmaxq_f32(a6_h, z);
            a7_l = vmaxq_f32(a7_l, z);
            a7_h = vmaxq_f32(a7_h, z);
        }
        let mut d = out_base;
        macro_rules! st {
            ($l:ident, $h:ident) => {{
                vst1q_f32(d, $l);
                vst1q_f32(d.add(4), $h);
            }};
        }
        st!(a0_l, a0_h);
        d = d.add(plane);
        st!(a1_l, a1_h);
        d = d.add(plane);
        st!(a2_l, a2_h);
        d = d.add(plane);
        st!(a3_l, a3_h);
        d = d.add(plane);
        st!(a4_l, a4_h);
        d = d.add(plane);
        st!(a5_l, a5_h);
        d = d.add(plane);
        st!(a6_l, a6_h);
        d = d.add(plane);
        st!(a7_l, a7_h);
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        let mut a0_l = f32x4_splat(bias[0]);
        let mut a0_h = a0_l;
        let mut a1_l = f32x4_splat(bias[1]);
        let mut a1_h = a1_l;
        let mut a2_l = f32x4_splat(bias[2]);
        let mut a2_h = a2_l;
        let mut a3_l = f32x4_splat(bias[3]);
        let mut a3_h = a3_l;
        let mut a4_l = f32x4_splat(bias[4]);
        let mut a4_h = a4_l;
        let mut a5_l = f32x4_splat(bias[5]);
        let mut a5_h = a5_l;
        let mut a6_l = f32x4_splat(bias[6]);
        let mut a6_h = a6_l;
        let mut a7_l = f32x4_splat(bias[7]);
        let mut a7_h = a7_l;
        let mut pp = panel.as_ptr().add(sub_off);
        let wp = w_packed_8.as_ptr();
        for &ic_u32 in nz_ics {
            let vl = v128_load(pp.cast());
            let vh = v128_load(pp.add(4).cast());
            pp = pp.add(panel_stride);
            let w_ptr = wp.add((ic_u32 as usize).wrapping_mul(8));
            let ww0 = v128_load(w_ptr.cast());
            let vw0 = i32x4_shuffle::<0, 0, 0, 0>(ww0, ww0);
            a0_l = f32x4_add(a0_l, f32x4_mul(vw0, vl));
            a0_h = f32x4_add(a0_h, f32x4_mul(vw0, vh));
            let vw1 = i32x4_shuffle::<1, 1, 1, 1>(ww0, ww0);
            a1_l = f32x4_add(a1_l, f32x4_mul(vw1, vl));
            a1_h = f32x4_add(a1_h, f32x4_mul(vw1, vh));
            let vw2 = i32x4_shuffle::<2, 2, 2, 2>(ww0, ww0);
            a2_l = f32x4_add(a2_l, f32x4_mul(vw2, vl));
            a2_h = f32x4_add(a2_h, f32x4_mul(vw2, vh));
            let vw3 = i32x4_shuffle::<3, 3, 3, 3>(ww0, ww0);
            a3_l = f32x4_add(a3_l, f32x4_mul(vw3, vl));
            a3_h = f32x4_add(a3_h, f32x4_mul(vw3, vh));
            let ww1 = v128_load(w_ptr.add(4).cast());
            let vw4 = i32x4_shuffle::<0, 0, 0, 0>(ww1, ww1);
            a4_l = f32x4_add(a4_l, f32x4_mul(vw4, vl));
            a4_h = f32x4_add(a4_h, f32x4_mul(vw4, vh));
            let vw5 = i32x4_shuffle::<1, 1, 1, 1>(ww1, ww1);
            a5_l = f32x4_add(a5_l, f32x4_mul(vw5, vl));
            a5_h = f32x4_add(a5_h, f32x4_mul(vw5, vh));
            let vw6 = i32x4_shuffle::<2, 2, 2, 2>(ww1, ww1);
            a6_l = f32x4_add(a6_l, f32x4_mul(vw6, vl));
            a6_h = f32x4_add(a6_h, f32x4_mul(vw6, vh));
            let vw7 = i32x4_shuffle::<3, 3, 3, 3>(ww1, ww1);
            a7_l = f32x4_add(a7_l, f32x4_mul(vw7, vl));
            a7_h = f32x4_add(a7_h, f32x4_mul(vw7, vh));
        }
        if let Some(mut r) = res_base {
            macro_rules! add_r {
                ($l:ident, $h:ident) => {{
                    $l = f32x4_add($l, v128_load(r.cast()));
                    $h = f32x4_add($h, v128_load(r.add(4).cast()));
                }};
            }
            add_r!(a0_l, a0_h);
            r = r.add(plane);
            add_r!(a1_l, a1_h);
            r = r.add(plane);
            add_r!(a2_l, a2_h);
            r = r.add(plane);
            add_r!(a3_l, a3_h);
            r = r.add(plane);
            add_r!(a4_l, a4_h);
            r = r.add(plane);
            add_r!(a5_l, a5_h);
            r = r.add(plane);
            add_r!(a6_l, a6_h);
            r = r.add(plane);
            add_r!(a7_l, a7_h);
        }
        if relu {
            let z = f32x4_splat(0.0);
            a0_l = f32x4_max(a0_l, z);
            a0_h = f32x4_max(a0_h, z);
            a1_l = f32x4_max(a1_l, z);
            a1_h = f32x4_max(a1_h, z);
            a2_l = f32x4_max(a2_l, z);
            a2_h = f32x4_max(a2_h, z);
            a3_l = f32x4_max(a3_l, z);
            a3_h = f32x4_max(a3_h, z);
            a4_l = f32x4_max(a4_l, z);
            a4_h = f32x4_max(a4_h, z);
            a5_l = f32x4_max(a5_l, z);
            a5_h = f32x4_max(a5_h, z);
            a6_l = f32x4_max(a6_l, z);
            a6_h = f32x4_max(a6_h, z);
            a7_l = f32x4_max(a7_l, z);
            a7_h = f32x4_max(a7_h, z);
        }
        let mut d = out_base;
        macro_rules! st {
            ($l:ident, $h:ident) => {{
                v128_store(d.cast(), $l);
                v128_store(d.add(4).cast(), $h);
            }};
        }
        st!(a0_l, a0_h);
        d = d.add(plane);
        st!(a1_l, a1_h);
        d = d.add(plane);
        st!(a2_l, a2_h);
        d = d.add(plane);
        st!(a3_l, a3_h);
        d = d.add(plane);
        st!(a4_l, a4_h);
        d = d.add(plane);
        st!(a5_l, a5_h);
        d = d.add(plane);
        st!(a6_l, a6_h);
        d = d.add(plane);
        st!(a7_l, a7_h);
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            conv1x1_panel_8x8_avx2(
                panel,
                panel_stride,
                sub_off,
                nz_ics,
                w_packed_8,
                bias,
                relu,
                res_base,
                out_base,
                plane,
            );
            return;
        }
        let mut a = [[0.0f32; 8]; 8];
        for r in 0..8 {
            a[r].fill(bias[r]);
        }
        for (row_idx, &ic_u32) in nz_ics.iter().enumerate() {
            let s = &panel[row_idx * panel_stride + sub_off..row_idx * panel_stride + sub_off + 8];
            let w8 = &w_packed_8[(ic_u32 as usize) * 8..(ic_u32 as usize + 1) * 8];
            for r in 0..8 {
                let wr = w8[r];
                for j in 0..8 {
                    a[r][j] += wr * s[j];
                }
            }
        }
        if let Some(rp) = res_base {
            for (r, row) in a.iter_mut().enumerate() {
                let res = std::slice::from_raw_parts(rp.add(r * plane), 8);
                for j in 0..8 {
                    row[j] += res[j];
                }
            }
        }
        if relu {
            for row in &mut a {
                for v in row {
                    if *v <= 0.0 {
                        *v = 0.0;
                    }
                }
            }
        }
        for (r, row) in a.iter().enumerate() {
            std::slice::from_raw_parts_mut(out_base.add(r * plane), 8).copy_from_slice(row);
        }
    }
}

/// Direct L1d-tiled SIMD 1x1 path for tiny `c_out < 4` (e.g. `sheet_head`, `tone_head1`)
/// avoiding unnecessary activation panel packing and full-plane zero pre-scans.
fn conv2d_1x1_small_oc(
    input: &[f32],
    plane: usize,
    p: &ConvParams,
    relu: bool,
    residual: Option<&[f32]>,
) -> Vec<f32> {
    let c_in = p.c_in;
    let c_out = p.c_out;
    let mut out = vec![0.0f32; c_out * plane];
    const CHUNK: usize = 2048; // 8 KiB L1d-resident output tile
    for oc in 0..c_out {
        let w_row = &p.w[oc * c_in..(oc + 1) * c_in];
        let bias = p.b[oc];
        let o_full = &mut out[oc * plane..(oc + 1) * plane];
        let r_full = residual.map(|r| &r[oc * plane..(oc + 1) * plane]);
        let mut off = 0usize;
        while off < plane {
            let len = plane.wrapping_sub(off).min(CHUNK);
            let o_slice = &mut o_full[off..off.wrapping_add(len)];
            o_slice.fill(bias);
            for (ic, &weight) in w_row.iter().enumerate() {
                let src = &input[ic.wrapping_mul(plane).wrapping_add(off)
                    ..ic.wrapping_mul(plane).wrapping_add(off).wrapping_add(len)];
                #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                {
                    use core::arch::aarch64::{
                        vaddq_f32, vdupq_n_f32, vld1q_f32, vmulq_f32, vst1q_f32,
                    };
                    let vec_end = len & !7;
                    let mut i = 0usize;
                    let sp = src.as_ptr();
                    let op = o_slice.as_mut_ptr();
                    // SAFETY: `i + 8 <= len` stays within `src` and `o_slice`.
                    unsafe {
                        let vw = vdupq_n_f32(weight);
                        while i < vec_end {
                            let s0 = vld1q_f32(sp.add(i));
                            let s1 = vld1q_f32(sp.add(i.wrapping_add(4)));
                            let a0 = vld1q_f32(op.add(i));
                            let a1 = vld1q_f32(op.add(i.wrapping_add(4)));
                            vst1q_f32(op.add(i), vaddq_f32(a0, vmulq_f32(vw, s0)));
                            vst1q_f32(op.add(i.wrapping_add(4)), vaddq_f32(a1, vmulq_f32(vw, s1)));
                            i = i.wrapping_add(8);
                        }
                    }
                    while i < len {
                        o_slice[i] += weight * src[i];
                        i = i.wrapping_add(1);
                    }
                }
                #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
                {
                    for (d, &s) in o_slice.iter_mut().zip(src) {
                        *d += weight * s;
                    }
                }
            }
            if let Some(rf) = r_full {
                for (d, &rv) in o_slice.iter_mut().zip(&rf[off..off.wrapping_add(len)]) {
                    *d += rv;
                }
            }
            if relu {
                relu_slice(o_slice);
            }
            off = off.wrapping_add(len);
        }
    }
    out
}

/// Spatial-strip-packed `conv2d_1x1` with optional fused `residual + ReLU` (for `ds_block`).
///
/// Uses 128-byte-aligned strips (`STRIP_PX = 96` floats = 3 Apple Silicon cache lines
/// = 6 x86_64 cache lines = `8 * 12 = 12 * 8`) to eliminate false sharing across
/// parallel Rayon chunks, reuses thread-local scratch buffers, skips zero input
/// channels whenever IEEE-754 bit-exact, and avoids packing overhead for `c_out < 4`.
pub(crate) fn conv2d_1x1_strip(
    input: &[f32],
    h: usize,
    w: usize,
    p: &ConvParams,
    relu: bool,
    residual: Option<&[f32]>,
) -> Vec<f32> {
    let plane = h * w;
    if plane == 0 || p.c_out == 0 {
        return Vec::new();
    }
    let c_in = p.c_in;
    let c_out = p.c_out;
    assert!(input.len() >= c_in * plane);
    assert!(p.w.len() >= c_out * c_in && p.b.len() >= c_out);
    if let Some(res) = residual {
        assert!(res.len() >= c_out * plane);
    }
    if c_out < 4 {
        return conv2d_1x1_small_oc(input, plane, p, relu, residual);
    }

    let mut out = vec![0.0f32; c_out * plane];
    let out_ptr = ChwOutPtr(out.as_mut_ptr());
    let skip_zeros = if relu {
        p.all_weights_finite
    } else {
        can_skip_zeros_without_relu(p)
    };

    // 96 floats = 384 bytes: multiple of 12, 8, and 128-byte Apple Silicon cache line (32 f32).
    const STRIP_PX: usize = 96;
    let num_strips = plane.div_ceil(STRIP_PX);
    let strips_per_chunk = (num_strips / 32).clamp(1, 4);
    let num_chunks = num_strips.div_ceil(strips_per_chunk);
    let blocks8 = c_out / 8;

    (0..num_chunks).into_par_iter().for_each(|chunk_idx| {
        PANEL_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            sc.ensure(c_in.wrapping_mul(STRIP_PX), c_in);
            let s0 = chunk_idx.wrapping_mul(strips_per_chunk);
            let s1 = s0.wrapping_add(strips_per_chunk).min(num_strips);

            for strip_idx in s0..s1 {
                let off = strip_idx.wrapping_mul(STRIP_PX);
                let len = plane.wrapping_sub(off).min(STRIP_PX);
                sc.nz_ics.clear();
                let mut dst_off = 0usize;
                for ic in 0..c_in {
                    let ic_off = ic.wrapping_mul(plane).wrapping_add(off);
                    let src = &input[ic_off..ic_off.wrapping_add(len)];
                    if !skip_zeros || slice_has_nonzero(src) {
                        sc.panel[dst_off..dst_off.wrapping_add(len)].copy_from_slice(src);
                        sc.nz_ics.push(ic as u32);
                        dst_off = dst_off.wrapping_add(len);
                    }
                }
                let out_strip_base = unsafe { out_ptr.as_ptr().add(off) };
                let res_strip_base = residual.map(|r| unsafe { r.as_ptr().add(off) });

                // 1. 8-oc blocks (reuses L1d-resident panel across all oc blocks).
                for b in 0..blocks8 {
                    let oc = b.wrapping_mul(8);
                    let wp = &p.w_packed_8[b.wrapping_mul(c_in).wrapping_mul(8)
                        ..b.wrapping_add(1).wrapping_mul(c_in).wrapping_mul(8)];
                    let bias = [
                        p.b[oc],
                        p.b[oc + 1],
                        p.b[oc + 2],
                        p.b[oc + 3],
                        p.b[oc + 4],
                        p.b[oc + 5],
                        p.b[oc + 6],
                        p.b[oc + 7],
                    ];
                    let oc_off = oc.wrapping_mul(plane);
                    let ob = unsafe { out_strip_base.add(oc_off) };
                    let rb = res_strip_base.map(|rp| unsafe { rp.add(oc_off) });
                    let mut x = 0usize;
                    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                    while x.wrapping_add(12) <= len {
                        unsafe {
                            conv1x1_panel_8x12_neon(
                                &sc.panel,
                                len,
                                x,
                                &sc.nz_ics,
                                wp,
                                bias,
                                relu,
                                rb.map(|rp| rp.add(x)),
                                ob.add(x),
                                plane,
                            );
                        }
                        x = x.wrapping_add(12);
                    }
                    while x.wrapping_add(8) <= len {
                        unsafe {
                            conv1x1_panel_8x8(
                                &sc.panel,
                                len,
                                x,
                                &sc.nz_ics,
                                wp,
                                bias,
                                relu,
                                rb.map(|rp| rp.add(x)),
                                ob.add(x),
                                plane,
                            );
                        }
                        x = x.wrapping_add(8);
                    }
                    if x < len {
                        let rem = len.wrapping_sub(x);
                        unsafe {
                            let o0 = std::slice::from_raw_parts_mut(ob.add(x), rem);
                            let o1 =
                                std::slice::from_raw_parts_mut(ob.add(plane.wrapping_add(x)), rem);
                            let o2 = std::slice::from_raw_parts_mut(
                                ob.add(plane.wrapping_mul(2).wrapping_add(x)),
                                rem,
                            );
                            let o3 = std::slice::from_raw_parts_mut(
                                ob.add(plane.wrapping_mul(3).wrapping_add(x)),
                                rem,
                            );
                            let o4 = std::slice::from_raw_parts_mut(
                                ob.add(plane.wrapping_mul(4).wrapping_add(x)),
                                rem,
                            );
                            let o5 = std::slice::from_raw_parts_mut(
                                ob.add(plane.wrapping_mul(5).wrapping_add(x)),
                                rem,
                            );
                            let o6 = std::slice::from_raw_parts_mut(
                                ob.add(plane.wrapping_mul(6).wrapping_add(x)),
                                rem,
                            );
                            let o7 = std::slice::from_raw_parts_mut(
                                ob.add(plane.wrapping_mul(7).wrapping_add(x)),
                                rem,
                            );
                            o0.fill(bias[0]);
                            o1.fill(bias[1]);
                            o2.fill(bias[2]);
                            o3.fill(bias[3]);
                            o4.fill(bias[4]);
                            o5.fill(bias[5]);
                            o6.fill(bias[6]);
                            o7.fill(bias[7]);
                            for (row_idx, &ic_u32) in sc.nz_ics.iter().enumerate() {
                                let row_off = row_idx.wrapping_mul(len);
                                let s =
                                    &sc.panel[row_off.wrapping_add(x)..row_off.wrapping_add(len)];
                                let w8 = &wp[(ic_u32 as usize).wrapping_mul(8)
                                    ..(ic_u32 as usize).wrapping_add(1).wrapping_mul(8)];
                                add_1x1_4oc(o0, o1, o2, o3, s, [w8[0], w8[1], w8[2], w8[3]]);
                                add_1x1_4oc(o4, o5, o6, o7, s, [w8[4], w8[5], w8[6], w8[7]]);
                            }
                            if let Some(rp) = rb {
                                for (r, o) in
                                    [o0, o1, o2, o3, o4, o5, o6, o7].into_iter().enumerate()
                                {
                                    let res = std::slice::from_raw_parts(
                                        rp.add(r.wrapping_mul(plane).wrapping_add(x)),
                                        rem,
                                    );
                                    for (d, &rv) in o.iter_mut().zip(res) {
                                        *d += rv;
                                    }
                                    if relu {
                                        relu_slice(o);
                                    }
                                }
                            } else if relu {
                                for o in [o0, o1, o2, o3, o4, o5, o6, o7] {
                                    relu_slice(o);
                                }
                            }
                        }
                    }
                }

                // 2. Remainder output channels (`c_out % 8`: 4-oc then 1-oc).
                let mut oc = blocks8.wrapping_mul(8);
                if oc.wrapping_add(4) <= c_out {
                    let b4 = oc / 4;
                    let wp = &p.w_packed_4[b4.wrapping_mul(c_in).wrapping_mul(4)
                        ..b4.wrapping_add(1).wrapping_mul(c_in).wrapping_mul(4)];
                    unsafe {
                        let o0 = std::slice::from_raw_parts_mut(
                            out_strip_base.add(oc.wrapping_mul(plane)),
                            len,
                        );
                        let o1 = std::slice::from_raw_parts_mut(
                            out_strip_base.add(oc.wrapping_add(1).wrapping_mul(plane)),
                            len,
                        );
                        let o2 = std::slice::from_raw_parts_mut(
                            out_strip_base.add(oc.wrapping_add(2).wrapping_mul(plane)),
                            len,
                        );
                        let o3 = std::slice::from_raw_parts_mut(
                            out_strip_base.add(oc.wrapping_add(3).wrapping_mul(plane)),
                            len,
                        );
                        o0.fill(p.b[oc]);
                        o1.fill(p.b[oc + 1]);
                        o2.fill(p.b[oc + 2]);
                        o3.fill(p.b[oc + 3]);
                        for (row_idx, &ic_u32) in sc.nz_ics.iter().enumerate() {
                            let s = &sc.panel[row_idx.wrapping_mul(len)
                                ..row_idx.wrapping_add(1).wrapping_mul(len)];
                            let w4 = &wp[(ic_u32 as usize).wrapping_mul(4)
                                ..(ic_u32 as usize).wrapping_add(1).wrapping_mul(4)];
                            add_1x1_4oc(o0, o1, o2, o3, s, [w4[0], w4[1], w4[2], w4[3]]);
                        }
                        if let Some(rp) = res_strip_base {
                            for (r, o) in [o0, o1, o2, o3].into_iter().enumerate() {
                                let res = std::slice::from_raw_parts(
                                    rp.add(oc.wrapping_add(r).wrapping_mul(plane)),
                                    len,
                                );
                                for (d, &rv) in o.iter_mut().zip(res) {
                                    *d += rv;
                                }
                                if relu {
                                    relu_slice(o);
                                }
                            }
                        } else if relu {
                            relu_slice(o0);
                            relu_slice(o1);
                            relu_slice(o2);
                            relu_slice(o3);
                        }
                    }
                    oc = oc.wrapping_add(4);
                }
                while oc < c_out {
                    let w_row = &p.w[oc.wrapping_mul(c_in)..oc.wrapping_add(1).wrapping_mul(c_in)];
                    unsafe {
                        let o = std::slice::from_raw_parts_mut(
                            out_strip_base.add(oc.wrapping_mul(plane)),
                            len,
                        );
                        o.fill(p.b[oc]);
                        for (row_idx, &ic_u32) in sc.nz_ics.iter().enumerate() {
                            let weight = w_row[ic_u32 as usize];
                            let s = &sc.panel[row_idx.wrapping_mul(len)
                                ..row_idx.wrapping_add(1).wrapping_mul(len)];
                            for (dst, &sv) in o.iter_mut().zip(s) {
                                *dst += weight * sv;
                            }
                        }
                        if let Some(rp) = res_strip_base {
                            let res =
                                std::slice::from_raw_parts(rp.add(oc.wrapping_mul(plane)), len);
                            for (dst, &rv) in o.iter_mut().zip(res) {
                                *dst += rv;
                            }
                        }
                        if relu {
                            relu_slice(o);
                        }
                    }
                    oc = oc.wrapping_add(1);
                }
            }
        });
    });
    out
}
