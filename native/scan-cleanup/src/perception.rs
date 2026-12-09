//! Lightweight zero-dependency semantic scan perception (`ScanPerceptionNet`).
//!
//! Runs a compact (~857K param, ~0.9 MB INT8 folded-BN) 3-head U-Net at
//! aspect-preserving 512x512 resolution once per page to predict:
//! - `sheet_mask` / `outside_mask`: physical book leaf vs scanner bed, pure-white
//!   PDF canvas border, or fingers/clips.
//! - `tone_mask` / `tone_prob_128`: continuous-tone photos, halftone illustrations,
//!   and manuscript/parchment plates that must not be crushed to 1-bit B&W.
//! - `gutter_profile` + `is_spread_prob`: 1D horizontal spread seam heatmap and
//!   spread probability (refined classically at full resolution).
//!
//! Safety invariant: low-resolution perception masks NEVER delete dark interior
//! ink pixels; they only mask outside-sheet scanner borders, guide spread splits,
//! and protect continuous-tone plates.

use crate::io::png::RgbImage;
use scan_primitives::parallel::prelude::*;
use scan_primitives::{BinaryImage, ComponentMap, GrayImage};
use std::collections::HashMap;
use std::sync::OnceLock;

const MODEL_BYTES: &[u8] = include_bytes!("models/scan_perception_v2.evbnet");

/// Minimum image dimension to invoke the neural perception model.
/// Tiny synthetic rasters used in unit tests bypass the network cleanly.
pub(crate) const MIN_PERCEPTION_DIM: usize = 128;

pub(crate) struct PagePerception {
    /// Physical paper sheet pixels at the analysis grid dimensions (`true` = inside sheet).
    pub sheet_mask: BinaryImage,
    /// Outside-sheet pixels at the analysis grid dimensions (`true` = bed / canvas / clip).
    pub outside_mask: BinaryImage,
    /// Continuous-tone preservation mask (`true` = photo / halftone / manuscript plate).
    pub tone_mask: BinaryImage,
    /// Unletterboxed 1D column gutter probabilities (length `width`, in `[0, 1]`).
    pub gutter_profile: Vec<f32>,
    /// Spread probability in `[0, 1]`.
    pub is_spread_prob: f32,
}

#[derive(Clone, Copy)]
struct LetterboxSpec {
    nw: usize,
    nh: usize,
    x0: usize,
    y0: usize,
}

struct Tensor {
    shape: Vec<usize>,
    /// Dequantized once on model load into contiguous f32 for fast SIMD-friendly inference.
    /// Total memory across all 857K params is ~3.4 MB (allocated once per process).
    data: Vec<f32>,
}

struct ConvParams {
    w: Vec<f32>,
    b: Vec<f32>,
    c_out: usize,
    c_in: usize,
    k: usize,
}

struct DsBlockParams {
    dw: ConvParams,
    pw: ConvParams,
    use_res: bool,
}

struct DecStageParams {
    up: ConvParams,
    conv: ConvParams,
    ds: DsBlockParams,
}

struct LoadedNet {
    stem1: ConvParams,
    stem2: ConvParams,
    enc2: [DsBlockParams; 2],
    enc3: [DsBlockParams; 2],
    enc4: [DsBlockParams; 2],
    bottleneck: [DsBlockParams; 2],
    dec4: DecStageParams,
    dec3: DecStageParams,
    dec2: DecStageParams,
    sheet_head: ConvParams,
    tone_head0: ConvParams,
    tone_head1: ConvParams,
    gutter0: ConvParams,
    gutter1: ConvParams,
    gutter2: ConvParams,
    spread0: ConvParams,
    spread1: ConvParams,
}

static GLOBAL_NET: OnceLock<LoadedNet> = OnceLock::new();

fn net() -> &'static LoadedNet {
    GLOBAL_NET.get_or_init(|| LoadedNet::from_bytes(MODEL_BYTES))
}

impl LoadedNet {
    fn from_bytes(bytes: &[u8]) -> Self {
        assert_eq!(&bytes[0..4], b"EVBN", "invalid evbnet magic");
        let mut cursor = 4usize;
        let read_u32 = |c: &mut usize| -> u32 {
            let v = u32::from_le_bytes(bytes[*c..*c + 4].try_into().expect("evbnet u32"));
            *c += 4;
            v
        };
        let version = read_u32(&mut cursor);
        assert_eq!(version, 1, "unsupported evbnet version");
        let _base = read_u32(&mut cursor);
        let num_tensors = read_u32(&mut cursor) as usize;

        let mut map: HashMap<String, Tensor> = HashMap::with_capacity(num_tensors);
        for _ in 0..num_tensors {
            let name_len = read_u32(&mut cursor) as usize;
            let name = std::str::from_utf8(&bytes[cursor..cursor + name_len])
                .expect("utf8 tensor name")
                .to_owned();
            cursor += name_len;
            let dtype = bytes[cursor];
            cursor += 1;
            let ndim = read_u32(&mut cursor) as usize;
            let mut shape = Vec::with_capacity(ndim);
            let mut numel = 1usize;
            for _ in 0..ndim {
                let d = read_u32(&mut cursor) as usize;
                shape.push(d);
                numel *= d;
            }
            let data = match dtype {
                0 => {
                    let mut out = Vec::with_capacity(numel);
                    for _ in 0..numel {
                        let v = f32::from_le_bytes(
                            bytes[cursor..cursor + 4].try_into().expect("evbnet f32"),
                        );
                        cursor += 4;
                        out.push(v);
                    }
                    out
                }
                1 => {
                    let c_out = shape[0];
                    let inner = numel / c_out;
                    let mut scales = Vec::with_capacity(c_out);
                    for _ in 0..c_out {
                        let s = f32::from_le_bytes(
                            bytes[cursor..cursor + 4].try_into().expect("evbnet scale"),
                        );
                        cursor += 4;
                        scales.push(s);
                    }
                    let mut out = Vec::with_capacity(numel);
                    for &s in &scales {
                        let row = &bytes[cursor..cursor + inner];
                        cursor += inner;
                        for &qb in row {
                            out.push((qb as i8) as f32 * s);
                        }
                    }
                    out
                }
                other => panic!("unsupported evbnet dtype {other}"),
            };
            map.insert(name, Tensor { shape, data });
        }

        let take_conv = |m: &mut HashMap<String, Tensor>, prefix: &str| -> ConvParams {
            let w = m
                .remove(&format!("{prefix}.w"))
                .unwrap_or_else(|| panic!("missing tensor {prefix}.w"));
            let b = m
                .remove(&format!("{prefix}.b"))
                .unwrap_or_else(|| panic!("missing tensor {prefix}.b"));
            let c_out = w.shape[0];
            let c_in = if w.shape.len() >= 2 { w.shape[1] } else { 1 };
            let k = if w.shape.len() >= 3 { w.shape[2] } else { 1 };
            ConvParams {
                w: w.data,
                b: b.data,
                c_out,
                c_in,
                k,
            }
        };

        let take_ds = |m: &mut HashMap<String, Tensor>, prefix: &str| -> DsBlockParams {
            let dw = take_conv(m, &format!("{prefix}.dw"));
            let pw = take_conv(m, &format!("{prefix}.pw"));
            let use_res = dw.c_out == pw.c_out;
            DsBlockParams { dw, pw, use_res }
        };

        let take_dec = |m: &mut HashMap<String, Tensor>, prefix: &str| -> DecStageParams {
            DecStageParams {
                up: take_conv(m, &format!("{prefix}.up")),
                conv: take_conv(m, &format!("{prefix}.conv")),
                ds: take_ds(m, &format!("{prefix}.ds")),
            }
        };

        Self {
            stem1: take_conv(&mut map, "stem1"),
            stem2: take_conv(&mut map, "stem2"),
            enc2: [take_ds(&mut map, "enc2.0"), take_ds(&mut map, "enc2.1")],
            enc3: [take_ds(&mut map, "enc3.0"), take_ds(&mut map, "enc3.1")],
            enc4: [take_ds(&mut map, "enc4.0"), take_ds(&mut map, "enc4.1")],
            bottleneck: [
                take_ds(&mut map, "bottleneck.0"),
                take_ds(&mut map, "bottleneck.1"),
            ],
            dec4: take_dec(&mut map, "dec4"),
            dec3: take_dec(&mut map, "dec3"),
            dec2: take_dec(&mut map, "dec2"),
            sheet_head: take_conv(&mut map, "sheet_head"),
            tone_head0: take_conv(&mut map, "tone_head.0"),
            tone_head1: take_conv(&mut map, "tone_head.1"),
            gutter0: take_conv(&mut map, "gutter_head.0"),
            gutter1: take_conv(&mut map, "gutter_head.1"),
            gutter2: take_conv(&mut map, "gutter_head.2"),
            spread0: take_conv(&mut map, "spread_fc.0"),
            spread1: take_conv(&mut map, "spread_fc.1"),
        }
    }

    /// Run raw forward pass on `[4, 512, 512]` CHW float32 tensor.
    /// Returns `(sheet_prob_128, tone_prob_128, gutter_prob_128, is_spread_prob)`.
    fn forward(&self, input: &[f32]) -> (Vec<f32>, Vec<f32>, Vec<f32>, f32) {
        let s1 = conv2d_3x3_s2_relu(input, 4, 512, 512, &self.stem1); // [24, 256, 256]
        let s2_in = conv2d_3x3_s2_relu(&s1, 24, 256, 256, &self.stem2); // [48, 128, 128]
        drop(s1);
        let s2 = ds_seq(&s2_in, 128, 128, &self.enc2); // [48, 128, 128]
        drop(s2_in);

        let p2 = maxpool2d_2x2(&s2, 48, 128, 128); // [48, 64, 64]
        let s3 = ds_seq(&p2, 64, 64, &self.enc3); // [96, 64, 64]
        drop(p2);

        let p3 = maxpool2d_2x2(&s3, 96, 64, 64); // [96, 32, 32]
        let s4 = ds_seq(&p3, 32, 32, &self.enc4); // [144, 32, 32]
        drop(p3);

        let p4 = maxpool2d_2x2(&s4, 144, 32, 32); // [144, 16, 16]
        let b = ds_seq(&p4, 16, 16, &self.bottleneck); // [192, 16, 16]
        drop(p4);

        let d4 = dec_stage(&b, &s4, 16, 16, &self.dec4); // [144, 32, 32]
        drop(s4);
        let d3 = dec_stage(&d4, &s3, 32, 32, &self.dec3); // [96, 64, 64]
        drop(d4);
        drop(s3);
        let d2 = dec_stage(&d3, &s2, 64, 64, &self.dec2); // [48, 128, 128]
        drop(d3);
        drop(s2);

        // Head 1: sheet_logits [1, 128, 128]
        let mut sheet = conv2d_1x1(&d2, 128, 128, &self.sheet_head, false);
        for v in &mut sheet {
            *v = sigmoid(*v);
        }

        // Head 2: tone_logits [1, 128, 128]
        let t0 = conv2d_3x3_s1_relu(&d2, 128, 128, &self.tone_head0);
        let mut tone = conv2d_1x1(&t0, 128, 128, &self.tone_head1, false);
        drop(t0);
        for v in &mut tone {
            *v = sigmoid(*v);
        }

        // Head 3: 1D column gutter heatmap [128]
        let c_d2 = self.dec2.ds.pw.c_out;
        let mut col_feat = vec![0.0f32; c_d2 * 128];
        for c in 0..c_d2 {
            let plane = &d2[c * 128 * 128..(c + 1) * 128 * 128];
            let out_c = &mut col_feat[c * 128..(c + 1) * 128];
            let mut sums = [0.0f32; 128];
            let mut maxs = [f32::NEG_INFINITY; 128];
            for y in 0..128 {
                let row = &plane[y * 128..(y + 1) * 128];
                for x in 0..128 {
                    let v = row[x];
                    sums[x] += v;
                    if v > maxs[x] {
                        maxs[x] = v;
                    }
                }
            }
            for x in 0..128 {
                out_c[x] = 0.5 * (sums[x] * (1.0 / 128.0)) + 0.5 * maxs[x];
            }
        }
        let g0 = conv1d_k5_relu(&col_feat, 128, &self.gutter0);
        let g1 = conv1d_k5_relu(&g0, 128, &self.gutter1);
        let mut gutter = conv1d_k1(&g1, 128, &self.gutter2);
        for v in &mut gutter {
            *v = sigmoid(*v);
        }

        // Head 4: spread classifier
        let c_b = self.bottleneck[1].pw.c_out;
        let mut fc_in = Vec::with_capacity(c_b + c_d2);
        for c in 0..c_b {
            let plane = &b[c * 256..(c + 1) * 256];
            let sum: f32 = plane.iter().copied().sum();
            fc_in.push(sum * (1.0 / 256.0));
        }
        for c in 0..c_d2 {
            let row = &col_feat[c * 128..(c + 1) * 128];
            let mx = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            fc_in.push(mx);
        }
        let h0 = linear(&fc_in, &self.spread0, true);
        let sp = linear(&h0, &self.spread1, false);
        let spread_prob = sigmoid(sp[0]);

        (sheet, tone, gutter, spread_prob)
    }
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x.clamp(-30.0, 30.0)).exp())
}

fn conv2d_3x3_s2_relu(input: &[f32], c_in: usize, h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let oh = h / 2;
    let ow = w / 2;
    let out_plane = oh * ow;
    let in_plane = h * w;
    let mut out = vec![0.0f32; p.c_out * out_plane];

    out.par_chunks_mut(out_plane)
        .enumerate()
        .for_each(|(oc, o_slice)| {
            o_slice.fill(p.b[oc]);
            for ic in 0..c_in {
                let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
                let w_base = (oc * c_in + ic) * 9;
                for oy in 0..oh {
                    let iy_c = (oy * 2) as isize;
                    let o_row = &mut o_slice[oy * ow..(oy + 1) * ow];
                    for ky in 0..3isize {
                        let iy = iy_c + ky - 1;
                        if iy < 0 || iy >= h as isize {
                            continue;
                        }
                        let in_row = &in_c[iy as usize * w..(iy as usize + 1) * w];
                        let w0 = p.w[w_base + ky as usize * 3];
                        let w1 = p.w[w_base + ky as usize * 3 + 1];
                        let w2 = p.w[w_base + ky as usize * 3 + 2];
                        o_row[0] += w1 * in_row[0] + w2 * in_row[1];
                        for (ox, out_px) in o_row.iter_mut().enumerate().take(ow - 1).skip(1) {
                            let ix = ox * 2;
                            *out_px += w0 * in_row[ix - 1] + w1 * in_row[ix] + w2 * in_row[ix + 1];
                        }
                        if ow > 1 {
                            let ox = ow - 1;
                            let ix = ox * 2;
                            let mut acc = w0 * in_row[ix - 1] + w1 * in_row[ix];
                            if ix + 1 < w {
                                acc += w2 * in_row[ix + 1];
                            }
                            o_row[ox] += acc;
                        }
                    }
                }
            }
            for v in o_slice {
                if *v < 0.0 {
                    *v = 0.0;
                }
            }
        });
    out
}

fn conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let plane = h * w;
    let mut out = vec![0.0f32; p.c_out * plane];
    out.par_chunks_mut(plane)
        .enumerate()
        .for_each(|(oc, o_slice)| {
            o_slice.fill(p.b[oc]);
            for ic in 0..p.c_in {
                let in_c = &input[ic * plane..(ic + 1) * plane];
                let w_base = (oc * p.c_in + ic) * 9;
                for ky in 0..3isize {
                    let y_start = if ky == 0 { 1 } else { 0 };
                    let y_end = if ky == 2 { h - 1 } else { h };
                    let w0 = p.w[w_base + ky as usize * 3];
                    let w1 = p.w[w_base + ky as usize * 3 + 1];
                    let w2 = p.w[w_base + ky as usize * 3 + 2];
                    for y in y_start..y_end {
                        let iy = (y as isize + ky - 1) as usize;
                        let in_row = &in_c[iy * w..(iy + 1) * w];
                        let o_row = &mut o_slice[y * w..(y + 1) * w];
                        for x in 0..w {
                            o_row[x] += w1 * in_row[x];
                        }
                        for x in 1..w {
                            o_row[x] += w0 * in_row[x - 1];
                        }
                        for x in 0..w - 1 {
                            o_row[x] += w2 * in_row[x + 1];
                        }
                    }
                }
            }
            for v in o_slice {
                if *v < 0.0 {
                    *v = 0.0;
                }
            }
        });
    out
}

fn dw_conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let plane = h * w;
    let mut out = vec![0.0f32; p.c_out * plane];
    out.par_chunks_mut(plane)
        .enumerate()
        .for_each(|(c, o_slice)| {
            let in_c = &input[c * plane..(c + 1) * plane];
            o_slice.fill(p.b[c]);
            let w_base = c * 9;
            for ky in 0..3isize {
                let y_start = if ky == 0 { 1 } else { 0 };
                let y_end = if ky == 2 { h - 1 } else { h };
                let w0 = p.w[w_base + ky as usize * 3];
                let w1 = p.w[w_base + ky as usize * 3 + 1];
                let w2 = p.w[w_base + ky as usize * 3 + 2];
                for y in y_start..y_end {
                    let iy = (y as isize + ky - 1) as usize;
                    let in_row = &in_c[iy * w..(iy + 1) * w];
                    let o_row = &mut o_slice[y * w..(y + 1) * w];
                    for x in 0..w {
                        o_row[x] += w1 * in_row[x];
                    }
                    for x in 1..w {
                        o_row[x] += w0 * in_row[x - 1];
                    }
                    for x in 0..w - 1 {
                        o_row[x] += w2 * in_row[x + 1];
                    }
                }
            }
            for v in o_slice {
                if *v < 0.0 {
                    *v = 0.0;
                }
            }
        });
    out
}

fn conv2d_1x1(input: &[f32], h: usize, w: usize, p: &ConvParams, relu: bool) -> Vec<f32> {
    let plane = h * w;
    let mut out = vec![0.0f32; p.c_out * plane];
    out.par_chunks_mut(plane)
        .enumerate()
        .for_each(|(oc, o_slice)| {
            o_slice.fill(p.b[oc]);
            let w_row = &p.w[oc * p.c_in..(oc + 1) * p.c_in];
            for (ic, &weight) in w_row.iter().enumerate() {
                let in_c = &input[ic * plane..(ic + 1) * plane];
                for (dst, &src) in o_slice.iter_mut().zip(in_c.iter()) {
                    *dst += weight * src;
                }
            }
            if relu {
                for v in o_slice {
                    if *v < 0.0 {
                        *v = 0.0;
                    }
                }
            }
        });
    out
}

fn ds_block(input: &[f32], h: usize, w: usize, blk: &DsBlockParams) -> Vec<f32> {
    let dw = dw_conv2d_3x3_s1_relu(input, h, w, &blk.dw);
    let mut pw = conv2d_1x1(&dw, h, w, &blk.pw, false);
    if blk.use_res {
        for (dst, &src) in pw.iter_mut().zip(input.iter()) {
            let v = *dst + src;
            *dst = if v > 0.0 { v } else { 0.0 };
        }
    } else {
        for dst in &mut pw {
            if *dst < 0.0 {
                *dst = 0.0;
            }
        }
    }
    pw
}

fn ds_seq(input: &[f32], h: usize, w: usize, blocks: &[DsBlockParams; 2]) -> Vec<f32> {
    let a = ds_block(input, h, w, &blocks[0]);
    ds_block(&a, h, w, &blocks[1])
}

fn maxpool2d_2x2(input: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
    let oh = h / 2;
    let ow = w / 2;
    let in_plane = h * w;
    let out_plane = oh * ow;
    let mut out = vec![0.0f32; c * out_plane];
    for ch in 0..c {
        let src = &input[ch * in_plane..(ch + 1) * in_plane];
        let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
        for oy in 0..oh {
            let r0 = &src[(oy * 2) * w..(oy * 2 + 1) * w];
            let r1 = &src[(oy * 2 + 1) * w..(oy * 2 + 2) * w];
            let o_row = &mut dst[oy * ow..(oy + 1) * ow];
            for (ox, out_px) in o_row.iter_mut().enumerate().take(ow) {
                let x = ox * 2;
                *out_px = r0[x].max(r0[x + 1]).max(r1[x]).max(r1[x + 1]);
            }
        }
    }
    out
}

/// Exact bilinear 2x upsampling matching PyTorch `align_corners=False`.
fn upsample_bilinear_2x(input: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
    let oh = h * 2;
    let ow = w * 2;
    let in_plane = h * w;
    let out_plane = oh * ow;
    let mut out = vec![0.0f32; c * out_plane];
    let mut x_idx0 = Vec::with_capacity(ow);
    let mut x_idx1 = Vec::with_capacity(ow);
    let mut x_w1 = Vec::with_capacity(ow);
    for ox in 0..ow {
        let sx = ((ox as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (w - 1) as f32);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        x_idx0.push(x0);
        x_idx1.push(x1);
        x_w1.push(sx - x0 as f32);
    }
    for ch in 0..c {
        let src = &input[ch * in_plane..(ch + 1) * in_plane];
        let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
        for oy in 0..oh {
            let sy = ((oy as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (h - 1) as f32);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(h - 1);
            let wy1 = sy - y0 as f32;
            let wy0 = 1.0 - wy1;
            let r0 = &src[y0 * w..(y0 + 1) * w];
            let r1 = &src[y1 * w..(y1 + 1) * w];
            let o_row = &mut dst[oy * ow..(oy + 1) * ow];
            for ox in 0..ow {
                let x0 = x_idx0[ox];
                let x1 = x_idx1[ox];
                let wx1 = x_w1[ox];
                let wx0 = 1.0 - wx1;
                let top = r0[x0] * wx0 + r0[x1] * wx1;
                let bot = r1[x0] * wx0 + r1[x1] * wx1;
                o_row[ox] = top * wy0 + bot * wy1;
            }
        }
    }
    out
}

fn dec_stage(
    low: &[f32],
    skip: &[f32],
    low_h: usize,
    low_w: usize,
    stage: &DecStageParams,
) -> Vec<f32> {
    let proj = conv2d_1x1(low, low_h, low_w, &stage.up, false);
    let up = upsample_bilinear_2x(&proj, stage.up.c_out, low_h, low_w);
    drop(proj);
    let mut cat = Vec::with_capacity(up.len() + skip.len());
    cat.extend_from_slice(&up);
    cat.extend_from_slice(skip);
    drop(up);
    let fused = conv2d_3x3_s1_relu(&cat, low_h * 2, low_w * 2, &stage.conv);
    drop(cat);
    ds_block(&fused, low_h * 2, low_w * 2, &stage.ds)
}

fn conv1d_k5_relu(input: &[f32], len: usize, p: &ConvParams) -> Vec<f32> {
    let mut out = vec![0.0f32; p.c_out * len];
    let pad = p.k / 2;
    for oc in 0..p.c_out {
        let o_slice = &mut out[oc * len..(oc + 1) * len];
        o_slice.fill(p.b[oc]);
        for ic in 0..p.c_in {
            let in_c = &input[ic * len..(ic + 1) * len];
            let w_base = (oc * p.c_in + ic) * p.k;
            for k in 0..p.k {
                let weight = p.w[w_base + k];
                let shift = k as isize - pad as isize;
                for (x, out_val) in o_slice.iter_mut().enumerate().take(len) {
                    let ix = x as isize + shift;
                    if ix >= 0 && ix < len as isize {
                        *out_val += weight * in_c[ix as usize];
                    }
                }
            }
        }
        for v in o_slice {
            if *v < 0.0 {
                *v = 0.0;
            }
        }
    }
    out
}

fn conv1d_k1(input: &[f32], len: usize, p: &ConvParams) -> Vec<f32> {
    let mut out = vec![0.0f32; p.c_out * len];
    for oc in 0..p.c_out {
        let o_slice = &mut out[oc * len..(oc + 1) * len];
        o_slice.fill(p.b[oc]);
        for ic in 0..p.c_in {
            let weight = p.w[oc * p.c_in + ic];
            let in_c = &input[ic * len..(ic + 1) * len];
            for (dst, &src) in o_slice.iter_mut().zip(in_c.iter()) {
                *dst += weight * src;
            }
        }
    }
    out
}

fn linear(input: &[f32], p: &ConvParams, relu: bool) -> Vec<f32> {
    let mut out = Vec::with_capacity(p.c_out);
    for oc in 0..p.c_out {
        let mut acc = p.b[oc];
        let w_row = &p.w[oc * p.c_in..(oc + 1) * p.c_in];
        for (&w, &x) in w_row.iter().zip(input.iter()) {
            acc += w * x;
        }
        if relu && acc < 0.0 {
            acc = 0.0;
        }
        out.push(acc);
    }
    out
}

fn letterbox_input(gray: &GrayImage, color: Option<&RgbImage>) -> (Vec<f32>, LetterboxSpec) {
    let (w, h) = (gray.width(), gray.height());
    let scale = 512.0 / w.max(h).max(1) as f64;
    let nw = ((w as f64 * scale).round() as usize).clamp(1, 512);
    let nh = ((h as f64 * scale).round() as usize).clamp(1, 512);
    let x0 = (512 - nw) / 2;
    let y0 = (512 - nh) / 2;

    let mut buf = vec![0.0f32; 4 * 512 * 512];
    let plane = 512 * 512;

    if let Some(rgb) = color.filter(|c| c.width() == w && c.height() == h) {
        let resized = rgb.resample_to_dimensions(nw, nh);
        for y in 0..nh {
            let dst_y = y0 + y;
            for x in 0..nw {
                let dst_x = x0 + x;
                let idx = dst_y * 512 + dst_x;
                let [r, g, b] = resized.get(x, y);
                buf[idx] = f32::from(r) * (1.0 / 255.0);
                buf[plane + idx] = f32::from(g) * (1.0 / 255.0);
                buf[2 * plane + idx] = f32::from(b) * (1.0 / 255.0);
                buf[3 * plane + idx] = 1.0;
            }
        }
    } else {
        let resized = gray.resample_to_dimensions(nw, nh);
        for y in 0..nh {
            let dst_y = y0 + y;
            let src_row = resized.row(y);
            for (x, &px) in src_row.iter().enumerate().take(nw) {
                let dst_x = x0 + x;
                let idx = dst_y * 512 + dst_x;
                let v = f32::from(px) * (1.0 / 255.0);
                buf[idx] = v;
                buf[plane + idx] = v;
                buf[2 * plane + idx] = v;
                buf[3 * plane + idx] = 1.0;
            }
        }
    }

    (buf, LetterboxSpec { nw, nh, x0, y0 })
}

#[inline]
fn sample_bilinear_128(grid: &[f32], gx: f32, gy: f32) -> f32 {
    let sx = (gx - 0.5).clamp(0.0, 127.0);
    let sy = (gy - 0.5).clamp(0.0, 127.0);
    let x0 = sx.floor() as usize;
    let y0 = sy.floor() as usize;
    let x1 = (x0 + 1).min(127);
    let y1 = (y0 + 1).min(127);
    let wx = sx - x0 as f32;
    let wy = sy - y0 as f32;
    let v00 = grid[y0 * 128 + x0];
    let v10 = grid[y0 * 128 + x1];
    let v01 = grid[y1 * 128 + x0];
    let v11 = grid[y1 * 128 + x1];
    let top = v00 * (1.0 - wx) + v10 * wx;
    let bot = v01 * (1.0 - wx) + v11 * wx;
    top * (1.0 - wy) + bot * wy
}

#[inline]
fn sample_linear_128(line: &[f32], gx: f32) -> f32 {
    let sx = (gx - 0.5).clamp(0.0, 127.0);
    let x0 = sx.floor() as usize;
    let x1 = (x0 + 1).min(127);
    let wx = sx - x0 as f32;
    line[x0] * (1.0 - wx) + line[x1] * wx
}

/// Border-connected exact-white PDF canvas mask (e.g. pure 255 surround around light-gray paper).
fn detect_white_canvas_border(gray: &GrayImage) -> BinaryImage {
    let (w, h) = (gray.width(), gray.height());
    let mut empty = BinaryImage::new(w, h);
    if w < 32 || h < 32 {
        return empty;
    }
    // Check interior paper p75; only strip pure-white 251+ surround when physical paper is dimmer.
    let mut hist = [0u32; 256];
    let mut count = 0u32;
    for y in (h / 8)..(7 * h / 8) {
        let row = gray.row(y);
        for x in ((w / 8)..(7 * w / 8)).step_by(2) {
            hist[usize::from(row[x])] += 1;
            count += 1;
        }
    }
    let target = (count as u64 * 75) / 100;
    let mut acc = 0u64;
    let mut interior_p75 = 255u8;
    for (v, &c) in hist.iter().enumerate() {
        acc += u64::from(c);
        if acc >= target {
            interior_p75 = v as u8;
            break;
        }
    }
    if interior_p75 >= 247 {
        return empty;
    }

    let mut cand = BinaryImage::new(w, h);
    for y in 0..h {
        let row = gray.row(y);
        for (x, &px) in row.iter().enumerate().take(w) {
            if px >= 253 {
                cand.set(x, y, true);
            }
        }
    }
    let comps = ComponentMap::from_binary(&cand);
    let mut is_edge = vec![false; comps.components().len() + 1];
    for x in 0..w {
        is_edge[comps.label_at(x, 0) as usize] = true;
        is_edge[comps.label_at(x, h - 1) as usize] = true;
    }
    for y in 0..h {
        is_edge[comps.label_at(0, y) as usize] = true;
        is_edge[comps.label_at(w - 1, y) as usize] = true;
    }
    is_edge[0] = false;

    // Validate flatness (>= 80% pixels >= 254) and sharp boundary drop (>= 10 levels
    // immediately outside the component) per edge-connected component so a valid white
    // strip on one side cannot smuggle a smooth scanner overexposure highlight elsewhere.
    let num_labels = comps.components().len() + 1;
    let mut comp_total = vec![0usize; num_labels];
    let mut comp_flat254 = vec![0usize; num_labels];
    for y in 0..h {
        let row = gray.row(y);
        for (x, &px) in row.iter().enumerate().take(w) {
            let lab = comps.label_at(x, y) as usize;
            if is_edge[lab] {
                comp_total[lab] += 1;
                if px >= 254 {
                    comp_flat254[lab] += 1;
                }
            }
        }
    }
    let mut valid_comp = vec![false; num_labels];
    for (lab, &edge) in is_edge.iter().enumerate().take(num_labels) {
        if !edge || comp_total[lab] == 0 || comp_flat254[lab] * 100 < comp_total[lab] * 80 {
            continue;
        }
        // Check median intensity in the 2px exterior ring around this component.
        let mut comp_mask = BinaryImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if comps.label_at(x, y) as usize == lab {
                    comp_mask.set(x, y, true);
                }
            }
        }
        let border_band =
            scan_primitives::morphology::dilate(&comp_mask, 2, 2).subtract(&comp_mask);
        let mut band_hist = [0u32; 256];
        let mut band_count = 0u64;
        for y in 0..h {
            let row = gray.row(y);
            for (x, &px) in row.iter().enumerate().take(w) {
                if border_band.get(x, y) {
                    band_hist[usize::from(px)] += 1;
                    band_count += 1;
                }
            }
        }
        if band_count == 0 {
            continue;
        }
        let band_target = band_count / 2;
        let mut band_acc = 0u64;
        let mut band_median = 255u8;
        for (v, &c) in band_hist.iter().enumerate() {
            band_acc += u64::from(c);
            if band_acc >= band_target {
                band_median = v as u8;
                break;
            }
        }
        if 255u8.saturating_sub(band_median) >= 10 {
            valid_comp[lab] = true;
        }
    }

    let mut white_count = 0usize;
    for y in 0..h {
        for x in 0..w {
            if valid_comp[comps.label_at(x, y) as usize] {
                empty.set(x, y, true);
                white_count += 1;
            }
        }
    }
    if white_count == 0 || white_count * 100 > w * h * 45 {
        return BinaryImage::new(w, h);
    }
    empty
}

/// Run `ScanPerceptionNet` on an upright analysis-grid page image.
/// Returns `None` for tiny synthetic rasters (`min(w, h) < 128`).
pub(crate) fn run_page_perception(
    gray: &GrayImage,
    color: Option<&RgbImage>,
) -> Option<PagePerception> {
    let (w, h) = (gray.width(), gray.height());
    if w.min(h) < MIN_PERCEPTION_DIM {
        return None;
    }

    let (input, lb) = letterbox_input(gray, color);
    let (sheet_128, tone_128, gutter_128, is_spread_prob) = net().forward(&input);

    let white_canvas = detect_white_canvas_border(gray);

    // Map sheet mask back to `(w, h)` and combine with exact white-canvas exclusion.
    let mut raw_sheet = BinaryImage::new(w, h);
    let sx_scale = lb.nw as f32 / w as f32;
    let sy_scale = lb.nh as f32 / h as f32;
    for y in 0..h {
        let gy = (lb.y0 as f32 + (y as f32 + 0.5) * sy_scale) * 0.25;
        for x in 0..w {
            if white_canvas.get(x, y) {
                continue;
            }
            let gx = (lb.x0 as f32 + (x as f32 + 0.5) * sx_scale) * 0.25;
            if sample_bilinear_128(&sheet_128, gx, gy) >= 0.45 {
                raw_sheet.set(x, y, true);
            }
        }
    }

    // Keep largest connected sheet component (if >= 20% of image), and fill interior holes
    // so only border-connected outside regions become `outside_mask`.
    let comps = ComponentMap::from_binary(&raw_sheet);
    let best = comps.components().iter().max_by_key(|c| c.area);
    let sheet_mask = if let Some(main_comp) = best.filter(|c| c.area * 5 >= w * h) {
        let mut main_only = BinaryImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if comps.label_at(x, y) == main_comp.label {
                    main_only.set(x, y, true);
                }
            }
        }
        // Only border-connected inverted regions are outside_sheet (never punch interior holes!)
        let inv = main_only.invert();
        let inv_comps = ComponentMap::from_binary(&inv);
        let mut edge_out = vec![false; inv_comps.components().len() + 1];
        for x in 0..w {
            edge_out[inv_comps.label_at(x, 0) as usize] = true;
            edge_out[inv_comps.label_at(x, h - 1) as usize] = true;
        }
        for y in 0..h {
            edge_out[inv_comps.label_at(0, y) as usize] = true;
            edge_out[inv_comps.label_at(w - 1, y) as usize] = true;
        }
        edge_out[0] = false;
        let mut filled = BinaryImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if !edge_out[inv_comps.label_at(x, y) as usize] {
                    filled.set(x, y, true);
                }
            }
        }
        filled
    } else {
        // Fallback: entire page is sheet minus exact white canvas
        white_canvas.invert()
    };

    // Slightly dilate outside_mask by 3px into non-edge transitions so the 255->233 canvas step
    // or dark scanner fringe never contaminates background or binarization.
    let base_outside = sheet_mask.invert();
    let has_white_canvas = white_canvas.count_black() > 0;
    // When a page has an exact digital white PDF canvas surround (e.g. pure 255
    // framing around 233 scanned paper), trust that pixel-exact boundary directly
    // instead of intersecting with coarse 128px sheet logits that can bite into
    // dark photo details touching the sheet rim.
    //
    // Otherwise, any outside-sheet region must be a physically verified dark,
    // achromatic scanner bed (never a colored margin strip, a dark presentation
    // slide, or shadowed interior paper) connected to the outer frame and
    // covering >= 4.5% of the page.
    let verified_outside = if has_white_canvas {
        white_canvas
    } else if base_outside.count_black() == 0 {
        base_outside
    } else {
        let mut inner_hist = [0u32; 256];
        let mut inner_cnt = 0u64;
        for y in (0..h).step_by(2) {
            let row = gray.row(y);
            for x in (0..w).step_by(2) {
                if !base_outside.get(x, y) {
                    inner_hist[usize::from(row[x])] += 1;
                    inner_cnt += 1;
                }
            }
        }
        let pct = |hist: &[u32; 256], cnt: u64, p: u64| -> u8 {
            let target = (cnt * p) / 100;
            let mut acc = 0u64;
            for (v, &c) in hist.iter().enumerate() {
                acc += u64::from(c);
                if acc >= target {
                    return v as u8;
                }
            }
            255
        };
        let paper_p80 = if inner_cnt > 0 {
            pct(&inner_hist, inner_cnt, 80)
        } else {
            235
        };
        let dark_bed_ceiling = paper_p80.saturating_sub(45).min(110);
        let mut physical_dark = BinaryImage::new(w, h);
        for y in 0..h {
            let row = gray.row(y);
            for (x, &px) in row.iter().enumerate().take(w) {
                if !base_outside.get(x, y) || px > dark_bed_ceiling {
                    continue;
                }
                if let Some(rgb) = color {
                    if rgb.width() == w && rgb.height() == h {
                        let [r, g, b] = rgb.get(x, y);
                        let chroma = r.max(g).max(b) - r.min(g).min(b);
                        if chroma > 28 {
                            continue;
                        }
                    }
                }
                physical_dark.set(x, y, true);
            }
        }
        // Keep only border-connected components of physically verified dark beds.
        let p_comps = ComponentMap::from_binary(&physical_dark);
        let mut edge_dark = vec![false; p_comps.components().len() + 1];
        for x in 0..w {
            edge_dark[p_comps.label_at(x, 0) as usize] = true;
            edge_dark[p_comps.label_at(x, h - 1) as usize] = true;
        }
        for y in 0..h {
            edge_dark[p_comps.label_at(0, y) as usize] = true;
            edge_dark[p_comps.label_at(w - 1, y) as usize] = true;
        }
        edge_dark[0] = false;
        let mut refined = BinaryImage::new(w, h);
        let mut refined_cnt = 0u64;
        for y in 0..h {
            for x in 0..w {
                if edge_dark[p_comps.label_at(x, y) as usize] {
                    refined.set(x, y, true);
                    refined_cnt += 1;
                }
            }
        }
        if (refined_cnt * 1000) >= ((w * h) as u64) * 45 {
            refined
        } else {
            BinaryImage::new(w, h)
        }
    };

    let outside_mask = if verified_outside.count_black() > 0 {
        let mut dilated = scan_primitives::morphology::dilate(&verified_outside, 3, 3);
        // Compute interior paper reference so 3-px halo expansion across a white
        // canvas step never erases dark authored ink sitting right at the sheet rim.
        let mut sheet_hist = [0u32; 256];
        let mut sheet_cnt = 0u64;
        for y in (0..h).step_by(2) {
            let row = gray.row(y);
            for x in (0..w).step_by(2) {
                if !verified_outside.get(x, y) {
                    sheet_hist[usize::from(row[x])] += 1;
                    sheet_cnt += 1;
                }
            }
        }
        let sheet_p80 = if sheet_cnt > 0 {
            let target = (sheet_cnt * 80) / 100;
            let mut acc = 0u64;
            let mut p80 = 235u8;
            for (v, &c) in sheet_hist.iter().enumerate() {
                acc += u64::from(c);
                if acc >= target {
                    p80 = v as u8;
                    break;
                }
            }
            p80
        } else {
            235u8
        };
        let white_frame_ink_guard = sheet_p80.saturating_sub(28);
        // Preserve full-bleed raster edges and dark authored pixels inside the sheet.
        for y in 0..h {
            let row = gray.row(y);
            for (x, &px) in row.iter().enumerate().take(w) {
                if !dilated.get(x, y) || verified_outside.get(x, y) {
                    continue;
                }
                let on_edge = x < 4 || x + 4 >= w || y < 4 || y + 4 >= h;
                if on_edge || (has_white_canvas && px < white_frame_ink_guard) {
                    dilated.set(x, y, false);
                }
            }
        }
        dilated
    } else {
        verified_outside
    };
    let final_sheet = outside_mask.invert();

    // Unletterbox tone mask
    let mut tone_mask = BinaryImage::new(w, h);
    for y in 0..h {
        let gy = (lb.y0 as f32 + (y as f32 + 0.5) * sy_scale) * 0.25;
        for x in 0..w {
            if !final_sheet.get(x, y) {
                continue;
            }
            let gx = (lb.x0 as f32 + (x as f32 + 0.5) * sx_scale) * 0.25;
            if sample_bilinear_128(&tone_128, gx, gy) >= 0.45 {
                tone_mask.set(x, y, true);
            }
        }
    }

    // Unletterbox 1D gutter profile
    let mut gutter_profile = Vec::with_capacity(w);
    for x in 0..w {
        let gx = (lb.x0 as f32 + (x as f32 + 0.5) * sx_scale) * 0.25;
        gutter_profile.push(sample_linear_128(&gutter_128, gx));
    }

    Some(PagePerception {
        sheet_mask: final_sheet,
        outside_mask,
        tone_mask,
        gutter_profile,
        is_spread_prob,
    })
}

/// Refine the 1D ML gutter peak to the exact minimum-ink column in a narrow band.
pub(crate) fn refine_gutter_from_profile(
    layout_plane: &GrayImage,
    sheet_mask: &BinaryImage,
    gutter_profile: &[f32],
    threshold: u8,
) -> Option<f64> {
    let (w, h) = (layout_plane.width(), layout_plane.height());
    if w < 64 || h < 64 || gutter_profile.len() != w {
        return None;
    }
    let lo = (w * 32) / 100;
    let hi = (w * 68) / 100;
    if hi <= lo + 2 {
        return None;
    }
    let coarse_x = (lo..hi)
        .max_by(|&a, &b| gutter_profile[a].total_cmp(&gutter_profile[b]))
        .unwrap_or(w / 2);
    let band_lo = coarse_x.saturating_sub(24).max(lo);
    let band_hi = (coarse_x + 25).min(hi);
    let y0 = h / 10;
    let y1 = (h * 9) / 10;
    let mut best_x = coarse_x;
    let mut best_score = f64::INFINITY;
    for x in band_lo..band_hi {
        let mut dark = 0usize;
        let mut total = 0usize;
        for y in y0..y1 {
            if sheet_mask.get(x, y) {
                total += 1;
                if layout_plane.get(x, y) < threshold {
                    dark += 1;
                }
            }
        }
        let ink_frac = dark as f64 / total.max(1) as f64;
        let dist_pen = (x as isize - coarse_x as isize).unsigned_abs() as f64 * 0.0005;
        let score = ink_frac + dist_pen;
        if score < best_score {
            best_score = score;
            best_x = x;
        }
    }
    Some(best_x as f64)
}

/// Center-band fraction of continuous-tone pixels (guards double-page photos from splitting).
pub(crate) fn center_band_tone_fraction(tone_mask: &BinaryImage, sheet_mask: &BinaryImage) -> f64 {
    let (w, h) = (tone_mask.width(), tone_mask.height());
    let x0 = (w * 35) / 100;
    let x1 = (w * 65) / 100;
    let mut tone_px = 0usize;
    let mut sheet_px = 0usize;
    for y in 0..h {
        for x in x0..x1 {
            if sheet_mask.get(x, y) {
                sheet_px += 1;
                if tone_mask.get(x, y) {
                    tone_px += 1;
                }
            }
        }
    }
    tone_px as f64 / sheet_px.max(1) as f64
}

/// Paint outside-sheet pixels with the sheet's interior median paper value so
/// white PDF canvases (255) and dark scanner beds (10..50) never contaminate
/// illumination estimation, thresholding, or content detection.
pub(crate) fn fill_outside_with_paper(gray: &GrayImage, sheet_mask: &BinaryImage) -> GrayImage {
    let (w, h) = (gray.width(), gray.height());
    let mut hist = [0u32; 256];
    let mut count = 0u64;
    for y in (0..h).step_by(2) {
        let row = gray.row(y);
        for x in (0..w).step_by(2) {
            if sheet_mask.get(x, y) {
                hist[usize::from(row[x])] += 1;
                count += 1;
            }
        }
    }
    if count == 0 {
        return gray.clone();
    }
    let target = (count * 80) / 100;
    let mut acc = 0u64;
    let mut paper_p80 = 235u8;
    for (v, &c) in hist.iter().enumerate() {
        acc += u64::from(c);
        if acc >= target {
            paper_p80 = v as u8;
            break;
        }
    }
    let mut out = gray.clone();
    for y in 0..h {
        let row = out.row_mut(y);
        for (x, px) in row.iter_mut().enumerate() {
            if !sheet_mask.get(x, y) {
                *px = paper_p80;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perception_net_loads_and_runs_cleanly_on_synthetic_spread() {
        // Synthetic 512x360 spread: white 255 canvas outside, 232 paper inside, dark gutter in center
        let (w, h) = (512, 360);
        let mut gray = GrayImage::new(w, h, 255);
        for y in 24..h - 24 {
            for x in 28..w - 28 {
                let mut v = 232i32;
                let dist_g = (x as i32 - (w as i32 / 2)).abs();
                if dist_g < 12 {
                    v -= (12 - dist_g) * 4;
                }
                // Text-like stripes on left and right leaves
                if (x > 55 && x < 215 || x > 295 && x < 455) && (y % 18 < 6) && (x % 7 < 4) {
                    v = 55;
                }
                gray.set(x, y, v.clamp(0, 255) as u8);
            }
        }
        let p = run_page_perception(&gray, None).expect("512x360 runs perception");
        assert!(
            p.outside_mask.get(4, 4),
            "white border should be outside_mask"
        );
        assert!(
            p.sheet_mask.get(120, 180),
            "interior leaf should be inside sheet"
        );
        assert!(
            p.tone_mask.count_black() < w * h / 4,
            "synthetic text spread should not be full tone"
        );
        let filled = fill_outside_with_paper(&gray, &p.sheet_mask);
        assert!(
            filled.get(4, 4) < 250,
            "outside canvas should be filled with interior paper"
        );
        assert!(
            p.is_spread_prob > 0.5,
            "expected spread prob > 0.5, got {}",
            p.is_spread_prob
        );
        let peak_x = p
            .gutter_profile
            .iter()
            .enumerate()
            .skip(w / 4)
            .take(w / 2)
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap_or(0);
        assert!(
            (peak_x as isize - (w as isize / 2)).abs() <= 28,
            "gutter peak {peak_x} too far from center {}",
            w / 2
        );
    }

    #[test]
    fn evbnet_matches_pytorch_reference_numerically() {
        let mut inp = vec![0.0f32; 4 * 512 * 512];
        let plane = 512 * 512;
        for y in 0..512 {
            for x in 0..512 {
                let inside = x > 30 && x < 482 && y > 24 && y < 488;
                let base = if inside { 0.85f32 } else { 0.0f32 };
                let v = (base + 0.1 * (x as f32 * 0.05).sin() * 0.5 + 0.05).clamp(0.0, 1.0);
                let idx = y * 512 + x;
                inp[idx] = v;
                inp[plane + idx] = v;
                inp[2 * plane + idx] = v;
                inp[3 * plane + idx] = 1.0;
            }
        }
        let t0 = std::time::Instant::now();
        let (sheet, tone, gutter, spread) = net().forward(&inp);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let sheet_mean: f32 = sheet.iter().copied().sum::<f32>() / sheet.len() as f32;
        let tone_mean: f32 = tone.iter().copied().sum::<f32>() / tone.len() as f32;
        let sheet_center = sheet[64 * 128 + 64];
        let sheet_corner = sheet[2 * 128 + 2];
        let gutter_max = gutter.iter().copied().fold(0.0f32, f32::max);
        eprintln!(
            "Rust EvbNet forward: {ms:.1} ms | sheet_mean={sheet_mean:.4} center={sheet_center:.4} corner={sheet_corner:.4} tone_mean={tone_mean:.4} gutter_max={gutter_max:.4} spread={spread:.6}"
        );
        // Reference from PyTorch FP32 (checkpoints_v2/parity_ref.json):
        // sheet_mean=0.7976, sheet_center=0.9971, sheet_corner=0.0010, tone_mean=0.3712, gutter_max=0.0615, spread=0.0001
        assert!(
            (sheet_mean - 0.7976).abs() < 0.02,
            "sheet_mean={sheet_mean}"
        );
        assert!(
            (sheet_center - 0.9971).abs() < 0.02,
            "sheet_center={sheet_center}"
        );
        assert!(
            (sheet_corner - 0.0010).abs() < 0.02,
            "sheet_corner={sheet_corner}"
        );
        assert!((tone_mean - 0.3712).abs() < 0.03, "tone_mean={tone_mean}");
        assert!(
            (gutter_max - 0.0615).abs() < 0.03,
            "gutter_max={gutter_max}"
        );
        assert!((spread - 0.0001).abs() < 0.02, "spread={spread}");
    }

    #[test]
    fn white_canvas_border_with_show_through_produces_zero_crust_and_keeps_ink() {
        let (w, h) = (360, 480);
        let mut img = GrayImage::new(w, h, 255);
        // Inner scanned paper at 233 inside a 24px pure-255 digital PDF canvas.
        for y in 24..h - 24 {
            for x in 24..w - 24 {
                img.set(x, y, 233);
            }
        }
        // Shallow reverse-page show-through at 212 (21 gray levels below paper).
        for y in 70..160 {
            for x in 70..280 {
                img.set(x, y, 212);
            }
        }
        // Crisp dark printed ink block (70) plus small isolated folio digit (75).
        for row in 0..4 {
            let y0 = 210 + row * 28;
            for y in y0..y0 + 10 {
                for x in 90..260 {
                    if (x / 6) % 2 == 0 {
                        img.set(x, y, 70);
                    }
                }
            }
        }
        for y in 400..418 {
            for x in 175..183 {
                img.set(x, y, 75);
            }
        }
        let wc = detect_white_canvas_border(&img);
        assert!(wc.get(2, 2), "outer 255 PDF canvas must be detected");
        assert!(!wc.get(w / 2, h / 2), "inner 233 paper must stay inside");

        let opts = crate::CleanupOptions {
            dpi: 150.0,
            layout: crate::LayoutMode::Single,
            output_mode: crate::OutputMode::Bw,
            crop_content: false,
            ..crate::CleanupOptions::default()
        };
        let res = crate::engine::render::clean_page(&img, &opts, 0).expect("clean_page");
        let out = &res.outputs[0].image;
        // Zero fabricated black crust on the 255->233 rim or the 212 show-through zone.
        let mut rim_black = 0usize;
        for y in 0..50 {
            for x in 0..out.width() {
                if out.get(x, y) < 128 {
                    rim_black += 1;
                }
            }
        }
        assert_eq!(rim_black, 0, "expected zero fabricated rim crust");
        let mut ghost_black = 0usize;
        for y in 75..155 {
            for x in 75..275 {
                if out.get(x, y) < 128 {
                    ghost_black += 1;
                }
            }
        }
        assert_eq!(ghost_black, 0, "expected zero promoted 212 show-through");
        // Both main text and isolated folio must survive intact.
        let mut folio_black = 0usize;
        for y in 395..425 {
            for x in 165..195 {
                if out.get(x, y) < 128 {
                    folio_black += 1;
                }
            }
        }
        assert!(
            folio_black >= 40,
            "expected isolated folio digit to survive, got {folio_black} px"
        );
    }

    #[test]
    fn smooth_overexposed_paper_is_not_mistaken_for_white_canvas() {
        let (w, h) = (320, 240);
        let mut img = GrayImage::new(w, h, 240);
        // Smooth illumination ramp reaching 255 at the top-center edge (like bright book paper).
        for y in 0..40 {
            for x in 100..220 {
                let v = (255usize.saturating_sub(y / 2)).min(255) as u8;
                img.set(x, y, v);
            }
        }
        let wc = detect_white_canvas_border(&img);
        assert_eq!(
            wc.count_black(),
            0,
            "smooth overexposed paper highlight must not trigger white-canvas mask"
        );
    }

    #[test]
    fn chromatic_margin_strips_and_dark_slides_are_not_erased_as_scanner_beds() {
        let (w, h) = (320, 240);
        let mut gray = GrayImage::new(w, h, 180);
        let mut rgb = RgbImage::new(w, h, [180, 180, 180]);
        // Dark-green book margin strips (chroma = 65) on left and right edges.
        for y in 0..h {
            for x in (0..40).chain(w - 40..w) {
                rgb.set(x, y, [40, 105, 40]);
                gray.set(x, y, 78);
            }
        }
        let p = run_page_perception(&gray, Some(&rgb)).expect("perception");
        assert_eq!(
            p.outside_mask.count_black(),
            0,
            "chromatic green margin strips must never be marked as outside scanner bed"
        );
    }
}
