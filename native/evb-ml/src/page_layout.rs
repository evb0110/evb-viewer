//! Compact folded-BN INT8 `PageLayoutNet` runner and region/gutter extractor.
//!
//! Input: aspect-preserving `[4, 512, 384]` RGB + valid letterbox mask.
//! Output: unletterboxed `[9, 64, 48]` semantic role probability grid (quantized
//! `u8`, base64-encoded), plus extracted vertical column gutters, table boxes,
//! and figure boxes in normalized `[0, 1]` displayed-page coordinates.

use crate::{
    conv1d_k1, conv1d_k5_relu, conv2d_1x1, conv2d_3x3_s1_relu, conv2d_3x3_s2_relu, dec_stage,
    ds_seq, letterbox_4ch, letterbox_4ch_gray, maxpool2d_2x2, sigmoid, ConvParams, DecStageParams,
    DsBlockParams, EvbNetArchive, LetterboxSpec,
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const PAGE_LAYOUT_MODEL_BYTES: &[u8] = include_bytes!("../models/page_layout_v1.evbnet");
static GLOBAL_PAGE_LAYOUT_MODEL: OnceLock<PageLayoutModel> = OnceLock::new();

pub fn global_page_layout_model() -> &'static PageLayoutModel {
    GLOBAL_PAGE_LAYOUT_MODEL.get_or_init(|| PageLayoutModel::from_bytes(PAGE_LAYOUT_MODEL_BYTES))
}

pub fn analyze_page_layout(
    src_w: usize,
    src_h: usize,
    sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
) -> PageLayoutAnalysis {
    global_page_layout_model().analyze(src_w, src_h, sample_rgb)
}

pub fn analyze_page_layout_gray(
    src_w: usize,
    src_h: usize,
    sample_gray: impl FnMut(usize, usize) -> u8,
) -> PageLayoutAnalysis {
    global_page_layout_model().analyze_gray(src_w, src_h, sample_gray)
}

pub const LAYOUT_IN_W: usize = 384;
pub const LAYOUT_IN_H: usize = 512;
pub const LAYOUT_OUT_W: usize = 96;
pub const LAYOUT_OUT_H: usize = 128;
pub const LAYOUT_GRID_W: usize = 48;
pub const LAYOUT_GRID_H: usize = 64;
pub const LAYOUT_NUM_CHANNELS: usize = 9;

pub const CH_BODY: usize = 0;
pub const CH_HEADING: usize = 1;
pub const CH_TABLE: usize = 2;
pub const CH_FIGURE: usize = 3;
pub const CH_NOTE: usize = 4;
pub const CH_HEADER_FOOTER: usize = 5;
pub const CH_CAPTION: usize = 6;
pub const CH_ASIDE: usize = 7;
pub const CH_COL_GUTTER: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutRegionBox {
    pub bbox: [f32; 4],
    pub confidence: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnGutter {
    pub x: f32,
    pub y_top: f32,
    pub y_bottom: f32,
    pub confidence: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageLayoutAnalysis {
    pub grid_width: usize,
    pub grid_height: usize,
    pub role_grid_base64: String,
    pub column_gutters: Vec<ColumnGutter>,
    pub table_boxes: Vec<LayoutRegionBox>,
    pub figure_boxes: Vec<LayoutRegionBox>,
}

pub struct PageLayoutModel {
    stem1: ConvParams,
    stem2: ConvParams,
    enc2: [DsBlockParams; 2],
    enc3: [DsBlockParams; 2],
    enc4: [DsBlockParams; 2],
    bottleneck: [DsBlockParams; 2],
    dec4: DecStageParams,
    dec3: DecStageParams,
    dec2: DecStageParams,
    mask_head0: ConvParams,
    mask_head1: ConvParams,
    gutter0: ConvParams,
    gutter1: ConvParams,
    gutter2: ConvParams,
}

impl PageLayoutModel {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut archive = EvbNetArchive::from_bytes(bytes);
        Self {
            stem1: archive.take_conv("stem1"),
            stem2: archive.take_conv("stem2"),
            enc2: [archive.take_ds("enc2.0"), archive.take_ds("enc2.1")],
            enc3: [archive.take_ds("enc3.0"), archive.take_ds("enc3.1")],
            enc4: [archive.take_ds("enc4.0"), archive.take_ds("enc4.1")],
            bottleneck: [
                archive.take_ds("bottleneck.0"),
                archive.take_ds("bottleneck.1"),
            ],
            dec4: archive.take_dec("dec4"),
            dec3: archive.take_dec("dec3"),
            dec2: archive.take_dec("dec2"),
            mask_head0: archive.take_conv("mask_head.0"),
            mask_head1: archive.take_conv("mask_head.1"),
            gutter0: archive.take_conv("gutter_head.0"),
            gutter1: archive.take_conv("gutter_head.1"),
            gutter2: archive.take_conv("gutter_head.2"),
        }
    }

    /// Raw forward pass on `[4, 512, 384]` CHW float32 input.
    /// Returns `(mask_probs [9 * 128 * 96], gutter_1d [96])`.
    pub fn forward(&self, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let s1 = conv2d_3x3_s2_relu(input, 4, LAYOUT_IN_H, LAYOUT_IN_W, &self.stem1); // 256x192
        let s2_in = conv2d_3x3_s2_relu(
            &s1,
            self.stem1.c_out,
            LAYOUT_IN_H / 2,
            LAYOUT_IN_W / 2,
            &self.stem2,
        ); // 128x96
        drop(s1);
        let s2 = ds_seq(&s2_in, LAYOUT_OUT_H, LAYOUT_OUT_W, &self.enc2);
        drop(s2_in);

        let c2 = self.enc2[1].pw.c_out;
        let p2 = maxpool2d_2x2(&s2, c2, LAYOUT_OUT_H, LAYOUT_OUT_W); // 64x48
        let s3 = ds_seq(&p2, LAYOUT_OUT_H / 2, LAYOUT_OUT_W / 2, &self.enc3);
        drop(p2);

        let c3 = self.enc3[1].pw.c_out;
        let p3 = maxpool2d_2x2(&s3, c3, LAYOUT_OUT_H / 2, LAYOUT_OUT_W / 2); // 32x24
        let s4 = ds_seq(&p3, LAYOUT_OUT_H / 4, LAYOUT_OUT_W / 4, &self.enc4);
        drop(p3);

        let c4 = self.enc4[1].pw.c_out;
        let p4 = maxpool2d_2x2(&s4, c4, LAYOUT_OUT_H / 4, LAYOUT_OUT_W / 4); // 16x12
        let b = ds_seq(&p4, LAYOUT_OUT_H / 8, LAYOUT_OUT_W / 8, &self.bottleneck);
        drop(p4);

        let d4 = dec_stage(&b, &s4, LAYOUT_OUT_H / 8, LAYOUT_OUT_W / 8, &self.dec4);
        drop(b);
        drop(s4);
        let d3 = dec_stage(&d4, &s3, LAYOUT_OUT_H / 4, LAYOUT_OUT_W / 4, &self.dec3);
        drop(d4);
        drop(s3);
        let d2 = dec_stage(&d3, &s2, LAYOUT_OUT_H / 2, LAYOUT_OUT_W / 2, &self.dec2);
        drop(d3);
        drop(s2);

        let m0 = conv2d_3x3_s1_relu(&d2, LAYOUT_OUT_H, LAYOUT_OUT_W, &self.mask_head0);
        let mut masks = conv2d_1x1(&m0, LAYOUT_OUT_H, LAYOUT_OUT_W, &self.mask_head1, false);
        drop(m0);
        for v in &mut masks {
            *v = sigmoid(*v);
        }

        let c_d2 = self.dec2.ds.pw.c_out;
        let mut col_feat = vec![0.0f32; c_d2 * LAYOUT_OUT_W];
        let plane = LAYOUT_OUT_H * LAYOUT_OUT_W;
        for c in 0..c_d2 {
            let p = &d2[c * plane..(c + 1) * plane];
            let out_c = &mut col_feat[c * LAYOUT_OUT_W..(c + 1) * LAYOUT_OUT_W];
            let mut sums = [0.0f32; LAYOUT_OUT_W];
            let mut maxs = [f32::NEG_INFINITY; LAYOUT_OUT_W];
            reduce_layout_cols(p, &mut sums, &mut maxs);
            let inv_h = 1.0 / LAYOUT_OUT_H as f32;
            for x in 0..LAYOUT_OUT_W {
                out_c[x] = 0.5 * (sums[x] * inv_h) + 0.5 * maxs[x];
            }
        }
        let g0 = conv1d_k5_relu(&col_feat, LAYOUT_OUT_W, &self.gutter0);
        let g1 = conv1d_k5_relu(&g0, LAYOUT_OUT_W, &self.gutter1);
        let mut gutter_1d = conv1d_k1(&g1, LAYOUT_OUT_W, &self.gutter2);
        for v in &mut gutter_1d {
            *v = sigmoid(*v);
        }

        (masks, gutter_1d)
    }

    pub fn analyze(
        &self,
        src_w: usize,
        src_h: usize,
        sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
    ) -> PageLayoutAnalysis {
        let (input, spec) = letterbox_4ch(src_w, src_h, LAYOUT_IN_W, LAYOUT_IN_H, sample_rgb);
        self.analyze_from_letterboxed(&input, spec)
    }

    pub fn analyze_gray(
        &self,
        src_w: usize,
        src_h: usize,
        sample_gray: impl FnMut(usize, usize) -> u8,
    ) -> PageLayoutAnalysis {
        let (input, spec) = letterbox_4ch_gray(src_w, src_h, LAYOUT_IN_W, LAYOUT_IN_H, sample_gray);
        self.analyze_from_letterboxed(&input, spec)
    }

    fn analyze_from_letterboxed(&self, input: &[f32], spec: LetterboxSpec) -> PageLayoutAnalysis {
        let (masks_raw, gutter_raw) = self.forward(input);
        let x_taps = build_unletterbox_x_taps(spec);
        let grid_f32 = unletterbox_masks_with_x_taps(&masks_raw, spec, &x_taps);
        let gutter_unlb = unletterbox_gutter_with_x_taps(&gutter_raw, &x_taps);

        let column_gutters = extract_column_gutters(&grid_f32, &gutter_unlb);
        let table_boxes = extract_connected_boxes(&grid_f32, CH_TABLE, 0.45, 0.012);
        let figure_boxes = extract_connected_boxes(&grid_f32, CH_FIGURE, 0.50, 0.015);

        let mut grid_u8 = Vec::with_capacity(grid_f32.len());
        for &v in &grid_f32 {
            grid_u8.push((v.clamp(0.0, 1.0) * 255.0).round() as u8);
        }

        PageLayoutAnalysis {
            grid_width: LAYOUT_GRID_W,
            grid_height: LAYOUT_GRID_H,
            role_grid_base64: encode_base64(&grid_u8),
            column_gutters,
            table_boxes,
            figure_boxes,
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `p` must contain at least
/// `LAYOUT_OUT_H * LAYOUT_OUT_W` elements.
unsafe fn reduce_layout_cols_avx2(
    p: &[f32],
    sums: &mut [f32; LAYOUT_OUT_W],
    maxs: &mut [f32; LAYOUT_OUT_W],
) {
    use core::arch::x86_64::{_mm256_add_ps, _mm256_loadu_ps, _mm256_max_ps, _mm256_storeu_ps};
    assert!(p.len() >= LAYOUT_OUT_H * LAYOUT_OUT_W);
    let sp = sums.as_mut_ptr();
    let mp = maxs.as_mut_ptr();
    for y in 0..LAYOUT_OUT_H {
        let rp = p.as_ptr().add(y.wrapping_mul(LAYOUT_OUT_W));
        let mut x = 0usize;
        while x < LAYOUT_OUT_W {
            let v = _mm256_loadu_ps(rp.add(x));
            let s = _mm256_loadu_ps(sp.add(x));
            let m = _mm256_loadu_ps(mp.add(x));
            _mm256_storeu_ps(sp.add(x), _mm256_add_ps(s, v));
            // `_mm256_max_ps(v, m)` selects `(v > m) ? v : m`, matching scalar `if v > maxs[x]`.
            _mm256_storeu_ps(mp.add(x), _mm256_max_ps(v, m));
            x = x.wrapping_add(8);
        }
    }
}

#[inline(always)]
fn reduce_layout_cols(p: &[f32], sums: &mut [f32; LAYOUT_OUT_W], maxs: &mut [f32; LAYOUT_OUT_W]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_add, f32x4_max, v128_load, v128_store};
        assert!(p.len() >= LAYOUT_OUT_H * LAYOUT_OUT_W);
        let sp = sums.as_mut_ptr();
        let mp = maxs.as_mut_ptr();
        for y in 0..LAYOUT_OUT_H {
            let rp = p[y * LAYOUT_OUT_W..(y + 1) * LAYOUT_OUT_W].as_ptr();
            let mut x = 0usize;
            while x + 4 <= LAYOUT_OUT_W {
                // SAFETY: `x + 4 <= LAYOUT_OUT_W` and `p.len() >= LAYOUT_OUT_H * LAYOUT_OUT_W`.
                unsafe {
                    let v = v128_load(rp.add(x).cast());
                    let s = v128_load(sp.add(x).cast());
                    let m = v128_load(mp.add(x).cast());
                    v128_store(sp.add(x).cast(), f32x4_add(s, v));
                    v128_store(mp.add(x).cast(), f32x4_max(m, v));
                }
                x += 4;
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{vaddq_f32, vld1q_f32, vmaxq_f32, vst1q_f32};
        assert!(p.len() >= LAYOUT_OUT_H * LAYOUT_OUT_W);
        let sp = sums.as_mut_ptr();
        let mp = maxs.as_mut_ptr();
        for y in 0..LAYOUT_OUT_H {
            // SAFETY: `y < LAYOUT_OUT_H` and `p.len() >= LAYOUT_OUT_H * LAYOUT_OUT_W`.
            let rp = unsafe { p.as_ptr().add(y.wrapping_mul(LAYOUT_OUT_W)) };
            let mut x = 0usize;
            while x < LAYOUT_OUT_W {
                // SAFETY: `LAYOUT_OUT_W` (96) is a multiple of 4, so `x + 4 <= LAYOUT_OUT_W`
                // stays within `rp`, `sums`, and `maxs`.
                unsafe {
                    let v = vld1q_f32(rp.add(x));
                    let s = vld1q_f32(sp.add(x));
                    let m = vld1q_f32(mp.add(x));
                    vst1q_f32(sp.add(x), vaddq_f32(s, v));
                    vst1q_f32(mp.add(x), vmaxq_f32(m, v));
                }
                x = x.wrapping_add(4);
            }
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: `is_x86_feature_detected!("avx2")` verified AVX2 support.
            unsafe {
                reduce_layout_cols_avx2(p, sums, maxs);
            }
            return;
        }
        for y in 0..LAYOUT_OUT_H {
            let row = &p[y * LAYOUT_OUT_W..(y + 1) * LAYOUT_OUT_W];
            for x in 0..LAYOUT_OUT_W {
                let v = row[x];
                sums[x] += v;
                if v > maxs[x] {
                    maxs[x] = v;
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct UnletterboxTap {
    i0: usize,
    i1: usize,
    w0: f32,
    w1: f32,
}

fn build_unletterbox_x_taps(spec: LetterboxSpec) -> [UnletterboxTap; LAYOUT_GRID_W] {
    let x0 = spec.x0 as f32 * (LAYOUT_OUT_W as f32 / LAYOUT_IN_W as f32);
    let nw = (spec.nw as f32 * (LAYOUT_OUT_W as f32 / LAYOUT_IN_W as f32)).max(1.0);
    std::array::from_fn(|ox| {
        let fx = (x0 + ((ox as f32 + 0.5) / LAYOUT_GRID_W as f32) * nw - 0.5)
            .clamp(0.0, (LAYOUT_OUT_W - 1) as f32);
        let ix0 = fx.floor() as usize;
        let ix1 = (ix0 + 1).min(LAYOUT_OUT_W - 1);
        let wx1 = fx - ix0 as f32;
        let wx0 = 1.0 - wx1;
        UnletterboxTap {
            i0: ix0,
            i1: ix1,
            w0: wx0,
            w1: wx1,
        }
    })
}

fn build_unletterbox_y_taps(spec: LetterboxSpec) -> [UnletterboxTap; LAYOUT_GRID_H] {
    let y0 = spec.y0 as f32 * (LAYOUT_OUT_H as f32 / LAYOUT_IN_H as f32);
    let nh = (spec.nh as f32 * (LAYOUT_OUT_H as f32 / LAYOUT_IN_H as f32)).max(1.0);
    std::array::from_fn(|oy| {
        let fy = (y0 + ((oy as f32 + 0.5) / LAYOUT_GRID_H as f32) * nh - 0.5)
            .clamp(0.0, (LAYOUT_OUT_H - 1) as f32);
        let iy0 = fy.floor() as usize;
        let iy1 = (iy0 + 1).min(LAYOUT_OUT_H - 1);
        let wy1 = fy - iy0 as f32;
        let wy0 = 1.0 - wy1;
        UnletterboxTap {
            i0: iy0,
            i1: iy1,
            w0: wy0,
            w1: wy1,
        }
    })
}

fn unletterbox_masks_with_x_taps(
    masks: &[f32],
    spec: LetterboxSpec,
    x_taps: &[UnletterboxTap; LAYOUT_GRID_W],
) -> Vec<f32> {
    let raw_plane = LAYOUT_OUT_H * LAYOUT_OUT_W;
    let out_plane = LAYOUT_GRID_H * LAYOUT_GRID_W;
    let mut out = vec![0.0f32; LAYOUT_NUM_CHANNELS * out_plane];
    let y_taps = build_unletterbox_y_taps(spec);

    for ch in 0..LAYOUT_NUM_CHANNELS {
        let src = &masks[ch * raw_plane..(ch + 1) * raw_plane];
        let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
        for (oy, yt) in y_taps.iter().enumerate() {
            let row0 = &src[yt.i0 * LAYOUT_OUT_W..(yt.i0 + 1) * LAYOUT_OUT_W];
            let row1 = &src[yt.i1 * LAYOUT_OUT_W..(yt.i1 + 1) * LAYOUT_OUT_W];
            let dst_row = &mut dst[oy * LAYOUT_GRID_W..(oy + 1) * LAYOUT_GRID_W];
            let wy0 = yt.w0;
            let wy1 = yt.w1;
            for (dst_px, xt) in dst_row.iter_mut().zip(x_taps.iter()) {
                let v00 = row0[xt.i0];
                let v10 = row0[xt.i1];
                let v01 = row1[xt.i0];
                let v11 = row1[xt.i1];
                *dst_px = (v00 * xt.w0 + v10 * xt.w1) * wy0 + (v01 * xt.w0 + v11 * xt.w1) * wy1;
            }
        }
    }
    out
}

fn unletterbox_gutter_with_x_taps(
    gutter_raw: &[f32],
    x_taps: &[UnletterboxTap; LAYOUT_GRID_W],
) -> Vec<f32> {
    let mut out = vec![0.0f32; LAYOUT_GRID_W];
    for (slot, xt) in out.iter_mut().zip(x_taps.iter()) {
        *slot = gutter_raw[xt.i0] * xt.w0 + gutter_raw[xt.i1] * xt.w1;
    }
    out
}

#[cfg(test)]
fn unletterbox_masks(masks: &[f32], spec: LetterboxSpec) -> Vec<f32> {
    let x_taps = build_unletterbox_x_taps(spec);
    unletterbox_masks_with_x_taps(masks, spec, &x_taps)
}

#[cfg(test)]
fn unletterbox_gutter(gutter_raw: &[f32], spec: LetterboxSpec) -> Vec<f32> {
    let x_taps = build_unletterbox_x_taps(spec);
    unletterbox_gutter_with_x_taps(gutter_raw, &x_taps)
}

fn extract_column_gutters(grid: &[f32], gutter_1d: &[f32]) -> Vec<ColumnGutter> {
    let plane = LAYOUT_GRID_W * LAYOUT_GRID_H;
    let g2d = &grid[CH_COL_GUTTER * plane..(CH_COL_GUTTER + 1) * plane];
    let mut combined = [0.0f32; LAYOUT_GRID_W];
    for x in 0..LAYOUT_GRID_W {
        let mut max_2d = 0.0f32;
        for y in 0..LAYOUT_GRID_H {
            max_2d = max_2d.max(g2d[y * LAYOUT_GRID_W + x]);
        }
        combined[x] = 0.55 * gutter_1d[x] + 0.45 * max_2d;
    }

    let min_x = (0.18 * LAYOUT_GRID_W as f32).round() as usize;
    let max_x = (0.82 * LAYOUT_GRID_W as f32).round() as usize;
    let mut peaks: Vec<(usize, f32)> = Vec::new();
    for x in min_x.max(1)..max_x.min(LAYOUT_GRID_W - 1) {
        let v = combined[x];
        if v >= 0.45 && v >= combined[x - 1] && v >= combined[x + 1] {
            peaks.push((x, v));
        }
    }
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1));

    let min_sep = (0.14 * LAYOUT_GRID_W as f32).round() as usize;
    let mut kept: Vec<(usize, f32)> = Vec::new();
    for (px, conf) in peaks {
        if kept.iter().all(|&(ox, _)| px.abs_diff(ox) >= min_sep) {
            kept.push((px, conf));
            if kept.len() >= 3 {
                break;
            }
        }
    }

    let mut result = Vec::new();
    for (px, conf) in kept {
        let mut y_min = LAYOUT_GRID_H;
        let mut y_max = 0usize;
        let x_lo = px.saturating_sub(1);
        let x_hi = (px + 1).min(LAYOUT_GRID_W - 1);
        for y in 0..LAYOUT_GRID_H {
            let mut row_max = 0.0f32;
            for x in x_lo..=x_hi {
                row_max = row_max.max(g2d[y * LAYOUT_GRID_W + x]);
            }
            if row_max >= 0.30 {
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
        }
        let (y_top, y_bottom) = if y_min <= y_max {
            (
                y_min as f32 / LAYOUT_GRID_H as f32,
                (y_max + 1) as f32 / LAYOUT_GRID_H as f32,
            )
        } else {
            (0.08, 0.92)
        };
        if y_bottom - y_top >= 0.12 {
            result.push(ColumnGutter {
                x: (px as f32 + 0.5) / LAYOUT_GRID_W as f32,
                y_top,
                y_bottom,
                confidence: conf.clamp(0.0, 1.0),
            });
        }
    }
    result.sort_by(|a, b| a.x.total_cmp(&b.x));
    result
}

fn extract_connected_boxes(
    grid: &[f32],
    channel: usize,
    threshold: f32,
    min_area_frac: f32,
) -> Vec<LayoutRegionBox> {
    let plane = LAYOUT_GRID_W * LAYOUT_GRID_H;
    let ch = &grid[channel * plane..(channel + 1) * plane];
    let mut visited = vec![false; plane];
    let mut stack = Vec::new();
    let mut boxes = Vec::new();
    let min_cells = ((plane as f32) * min_area_frac).ceil() as usize;

    for sy in 0..LAYOUT_GRID_H {
        for sx in 0..LAYOUT_GRID_W {
            let start = sy * LAYOUT_GRID_W + sx;
            if visited[start] || ch[start] < threshold {
                continue;
            }
            visited[start] = true;
            stack.push((sx, sy));
            let mut min_x = sx;
            let mut max_x = sx;
            let mut min_y = sy;
            let mut max_y = sy;
            let mut count = 0usize;
            let mut conf_sum = 0.0f32;

            while let Some((x, y)) = stack.pop() {
                let idx = y * LAYOUT_GRID_W + x;
                count += 1;
                conf_sum += ch[idx];
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                let neighbors = [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < LAYOUT_GRID_W && ny < LAYOUT_GRID_H {
                        let nidx = ny * LAYOUT_GRID_W + nx;
                        if !visited[nidx] && ch[nidx] >= threshold {
                            visited[nidx] = true;
                            stack.push((nx, ny));
                        }
                    }
                }
            }

            if count >= min_cells.max(4) {
                boxes.push(LayoutRegionBox {
                    bbox: [
                        min_x as f32 / LAYOUT_GRID_W as f32,
                        min_y as f32 / LAYOUT_GRID_H as f32,
                        (max_x + 1) as f32 / LAYOUT_GRID_W as f32,
                        (max_y + 1) as f32 / LAYOUT_GRID_H as f32,
                    ],
                    confidence: (conf_sum / count as f32).clamp(0.0, 1.0),
                });
            }
        }
    }
    boxes.sort_by(|a, b| {
        a.bbox[1]
            .total_cmp(&b.bbox[1])
            .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
    });
    boxes
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_layout_evbnet_matches_pytorch_reference_numerically() {
        let model = global_page_layout_model();
        let plane = LAYOUT_IN_H * LAYOUT_IN_W;
        let mut inp = vec![0.0f32; 4 * plane];
        for y in 0..LAYOUT_IN_H {
            for x in 0..LAYOUT_IN_W {
                let inside = x > 24 && x < LAYOUT_IN_W - 24 && y > 20 && y < LAYOUT_IN_H - 20;
                let v = ((if inside { 0.85 } else { 0.0 }) + 0.1 * (y as f32 * 0.08).sin())
                    .clamp(0.0, 1.0);
                let idx = y * LAYOUT_IN_W + x;
                inp[idx] = v;
                inp[plane + idx] = v;
                inp[2 * plane + idx] = v;
                inp[3 * plane + idx] = 1.0;
            }
        }
        let (masks, gutter) = model.forward(&inp);
        let out_plane = LAYOUT_OUT_H * LAYOUT_OUT_W;
        let expected_means = [
            0.054293f32,
            0.000122,
            0.124396,
            0.000799,
            0.000118,
            0.000036,
            0.000001,
            0.000004,
            0.000441,
        ];
        for (ch, &exp) in expected_means.iter().enumerate() {
            let slice = &masks[ch * out_plane..(ch + 1) * out_plane];
            let mean: f32 = slice.iter().copied().sum::<f32>() / out_plane as f32;
            assert!(
                (mean - exp).abs() < 0.015,
                "channel {ch} mean drift: rust={mean} pytorch={exp}"
            );
        }
        let g_mean: f32 = gutter.iter().copied().sum::<f32>() / gutter.len() as f32;
        assert!(
            (g_mean - 0.000533).abs() < 0.01,
            "gutter mean drift: rust={g_mean}"
        );
    }

    #[test]
    fn analyze_page_layout_produces_valid_grid_and_base64() {
        let analysis = analyze_page_layout(600, 800, |x, y| {
            let dark =
                y > 80 && y < 720 && ((x > 50 && x < 260) || (x > 340 && x < 550)) && (y % 18 < 6);
            if dark {
                [40, 40, 40]
            } else {
                [240, 240, 240]
            }
        });
        assert_eq!(analysis.grid_width, LAYOUT_GRID_W);
        assert_eq!(analysis.grid_height, LAYOUT_GRID_H);
        // 9 * 48 * 64 = 27648 bytes -> 36864 base64 chars
        assert_eq!(analysis.role_grid_base64.len(), 36864);
    }

    fn ref_unletterbox_masks(masks: &[f32], spec: LetterboxSpec) -> Vec<f32> {
        let raw_plane = LAYOUT_OUT_H * LAYOUT_OUT_W;
        let out_plane = LAYOUT_GRID_H * LAYOUT_GRID_W;
        let mut out = vec![0.0f32; LAYOUT_NUM_CHANNELS * out_plane];

        let x0 = spec.x0 as f32 * (LAYOUT_OUT_W as f32 / LAYOUT_IN_W as f32);
        let y0 = spec.y0 as f32 * (LAYOUT_OUT_H as f32 / LAYOUT_IN_H as f32);
        let nw = (spec.nw as f32 * (LAYOUT_OUT_W as f32 / LAYOUT_IN_W as f32)).max(1.0);
        let nh = (spec.nh as f32 * (LAYOUT_OUT_H as f32 / LAYOUT_IN_H as f32)).max(1.0);

        for ch in 0..LAYOUT_NUM_CHANNELS {
            let src = &masks[ch * raw_plane..(ch + 1) * raw_plane];
            let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
            for oy in 0..LAYOUT_GRID_H {
                let fy = (y0 + ((oy as f32 + 0.5) / LAYOUT_GRID_H as f32) * nh - 0.5)
                    .clamp(0.0, (LAYOUT_OUT_H - 1) as f32);
                let iy0 = fy.floor() as usize;
                let iy1 = (iy0 + 1).min(LAYOUT_OUT_H - 1);
                let wy1 = fy - iy0 as f32;
                let wy0 = 1.0 - wy1;
                for ox in 0..LAYOUT_GRID_W {
                    let fx = (x0 + ((ox as f32 + 0.5) / LAYOUT_GRID_W as f32) * nw - 0.5)
                        .clamp(0.0, (LAYOUT_OUT_W - 1) as f32);
                    let ix0 = fx.floor() as usize;
                    let ix1 = (ix0 + 1).min(LAYOUT_OUT_W - 1);
                    let wx1 = fx - ix0 as f32;
                    let wx0 = 1.0 - wx1;
                    let v00 = src[iy0 * LAYOUT_OUT_W + ix0];
                    let v10 = src[iy0 * LAYOUT_OUT_W + ix1];
                    let v01 = src[iy1 * LAYOUT_OUT_W + ix0];
                    let v11 = src[iy1 * LAYOUT_OUT_W + ix1];
                    dst[oy * LAYOUT_GRID_W + ox] =
                        (v00 * wx0 + v10 * wx1) * wy0 + (v01 * wx0 + v11 * wx1) * wy1;
                }
            }
        }
        out
    }

    fn ref_unletterbox_gutter(gutter_raw: &[f32], spec: LetterboxSpec) -> Vec<f32> {
        let x0 = spec.x0 as f32 * (LAYOUT_OUT_W as f32 / LAYOUT_IN_W as f32);
        let nw = (spec.nw as f32 * (LAYOUT_OUT_W as f32 / LAYOUT_IN_W as f32)).max(1.0);
        let mut out = vec![0.0f32; LAYOUT_GRID_W];
        for (ox, slot) in out.iter_mut().enumerate().take(LAYOUT_GRID_W) {
            let fx = (x0 + ((ox as f32 + 0.5) / LAYOUT_GRID_W as f32) * nw - 0.5)
                .clamp(0.0, (LAYOUT_OUT_W - 1) as f32);
            let ix0 = fx.floor() as usize;
            let ix1 = (ix0 + 1).min(LAYOUT_OUT_W - 1);
            let wx1 = fx - ix0 as f32;
            *slot = gutter_raw[ix0] * (1.0 - wx1) + gutter_raw[ix1] * wx1;
        }
        out
    }

    #[test]
    fn unletterbox_masks_and_gutter_match_scalar_reference_to_bits() {
        let masks: Vec<f32> = (0..(LAYOUT_NUM_CHANNELS * LAYOUT_OUT_H * LAYOUT_OUT_W))
            .map(|i| ((i.wrapping_mul(2654435761) >> 8) & 0xffff) as f32 / 65535.0)
            .collect();
        let gutter: Vec<f32> = (0..LAYOUT_OUT_W)
            .map(|i| ((i.wrapping_mul(1103515245).wrapping_add(12345)) & 0xffff) as f32 / 65535.0)
            .collect();

        for spec in [
            LetterboxSpec {
                nw: 384,
                nh: 512,
                x0: 0,
                y0: 0,
            },
            LetterboxSpec {
                nw: 362,
                nh: 512,
                x0: 11,
                y0: 0,
            },
            LetterboxSpec {
                nw: 384,
                nh: 288,
                x0: 0,
                y0: 112,
            },
            LetterboxSpec {
                nw: 1,
                nh: 512,
                x0: 191,
                y0: 0,
            },
            LetterboxSpec {
                nw: 384,
                nh: 1,
                x0: 0,
                y0: 255,
            },
        ] {
            let want_m = ref_unletterbox_masks(&masks, spec);
            let got_m = unletterbox_masks(&masks, spec);
            assert_eq!(got_m.len(), want_m.len());
            for (i, (&g, &w)) in got_m.iter().zip(want_m.iter()).enumerate() {
                assert_eq!(
                    g.to_bits(),
                    w.to_bits(),
                    "unletterbox_masks mismatch at {i} for {spec:?}"
                );
            }

            let want_g = ref_unletterbox_gutter(&gutter, spec);
            let got_g = unletterbox_gutter(&gutter, spec);
            assert_eq!(got_g.len(), want_g.len());
            for (i, (&g, &w)) in got_g.iter().zip(want_g.iter()).enumerate() {
                assert_eq!(
                    g.to_bits(),
                    w.to_bits(),
                    "unletterbox_gutter mismatch at {i} for {spec:?}"
                );
            }
        }
    }
}
