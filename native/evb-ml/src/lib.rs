//! Shared zero-dependency pure-Rust `.evbnet` neural inference kernels for EVB Viewer.
//!
//! Executes folded-BatchNorm per-output-channel symmetric INT8 models (`EVBN` v1)
//! identically across native targets, single-thread browser WASM (`wasm32-unknown-unknown`),
//! and threaded desktop WASM (`wasm32-wasip1-threads`).

use scan_primitives::parallel::prelude::*;
use std::collections::HashMap;

pub mod orientation;
pub mod page_layout;
pub mod table_grid;

/// Raw dequantized tensor loaded from an `.evbnet` archive.
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
}

/// Parameters for a folded Conv2d / Conv1d / Linear layer.
pub struct ConvParams {
    pub w: Vec<f32>,
    pub b: Vec<f32>,
    pub c_out: usize,
    pub c_in: usize,
    pub k: usize,
}

/// Depthwise-separable 3x3 + 1x1 block with optional identity residual.
pub struct DsBlockParams {
    pub dw: ConvParams,
    pub pw: ConvParams,
    pub use_res: bool,
}

/// U-Net decoder stage: 1x1 projection + 2x bilinear upsample + skip concat + 3x3 conv + DS block.
pub struct DecStageParams {
    pub up: ConvParams,
    pub conv: ConvParams,
    pub ds: DsBlockParams,
}

/// Aspect-preserving letterbox geometry inside a target `(dst_w, dst_h)` canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LetterboxSpec {
    pub nw: usize,
    pub nh: usize,
    pub x0: usize,
    pub y0: usize,
}

/// Parsed `.evbnet` v1 tensor archive (weights dequantized once on load).
pub struct EvbNetArchive {
    pub base: u32,
    tensors: HashMap<String, Tensor>,
}

impl EvbNetArchive {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        assert_eq!(&bytes[0..4], b"EVBN", "invalid evbnet magic");
        let mut cursor = 4usize;
        let read_u32 = |c: &mut usize| -> u32 {
            let v = u32::from_le_bytes(bytes[*c..*c + 4].try_into().expect("evbnet u32"));
            *c += 4;
            v
        };
        let version = read_u32(&mut cursor);
        assert_eq!(version, 1, "unsupported evbnet version");
        let base = read_u32(&mut cursor);
        let num_tensors = read_u32(&mut cursor) as usize;

        let mut tensors: HashMap<String, Tensor> = HashMap::with_capacity(num_tensors);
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
            tensors.insert(name, Tensor { shape, data });
        }

        Self { base, tensors }
    }

    pub fn take_conv(&mut self, prefix: &str) -> ConvParams {
        let w = self
            .tensors
            .remove(&format!("{prefix}.w"))
            .unwrap_or_else(|| panic!("missing tensor {prefix}.w"));
        let b = self
            .tensors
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
    }

    pub fn take_ds(&mut self, prefix: &str) -> DsBlockParams {
        let dw = self.take_conv(&format!("{prefix}.dw"));
        let pw = self.take_conv(&format!("{prefix}.pw"));
        let use_res = dw.c_out == pw.c_out;
        DsBlockParams { dw, pw, use_res }
    }

    pub fn take_dec(&mut self, prefix: &str) -> DecStageParams {
        DecStageParams {
            up: self.take_conv(&format!("{prefix}.up")),
            conv: self.take_conv(&format!("{prefix}.conv")),
            ds: self.take_ds(&format!("{prefix}.ds")),
        }
    }
}

#[inline]
pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x.clamp(-30.0, 30.0)).exp())
}

pub fn conv2d_3x3_s2_relu(
    input: &[f32],
    c_in: usize,
    h: usize,
    w: usize,
    p: &ConvParams,
) -> Vec<f32> {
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

pub fn conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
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

pub fn dw_conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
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

pub fn conv2d_1x1(input: &[f32], h: usize, w: usize, p: &ConvParams, relu: bool) -> Vec<f32> {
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

pub fn ds_block(input: &[f32], h: usize, w: usize, blk: &DsBlockParams) -> Vec<f32> {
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

pub fn ds_seq(input: &[f32], h: usize, w: usize, blocks: &[DsBlockParams; 2]) -> Vec<f32> {
    let a = ds_block(input, h, w, &blocks[0]);
    ds_block(&a, h, w, &blocks[1])
}

pub fn maxpool2d_2x2(input: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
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
pub fn upsample_bilinear_2x(input: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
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

pub fn dec_stage(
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

pub fn conv1d_k5_relu(input: &[f32], len: usize, p: &ConvParams) -> Vec<f32> {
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

pub fn conv1d_k1(input: &[f32], len: usize, p: &ConvParams) -> Vec<f32> {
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

pub fn linear(input: &[f32], p: &ConvParams, relu: bool) -> Vec<f32> {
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

/// Aspect-preserving bilinear letterbox into a `[4, dst_h, dst_w]` CHW buffer
/// (`R, G, B in [0, 1]` + `valid_mask in {0, 1}`) from a pixel sampling callback.
pub fn letterbox_4ch(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    mut sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
) -> (Vec<f32>, LetterboxSpec) {
    let scale = (dst_w as f32 / src_w.max(1) as f32).min(dst_h as f32 / src_h.max(1) as f32);
    let nw = ((src_w as f32 * scale).round() as usize).clamp(1, dst_w);
    let nh = ((src_h as f32 * scale).round() as usize).clamp(1, dst_h);
    let x0 = (dst_w - nw) / 2;
    let y0 = (dst_h - nh) / 2;
    let plane = dst_h * dst_w;
    let mut buf = vec![0.0f32; 4 * plane];

    for dy in 0..nh {
        let sy = ((dy as f32 + 0.5) * src_h as f32 / nh as f32 - 0.5)
            .clamp(0.0, (src_h.saturating_sub(1)) as f32);
        let sy0 = sy.floor() as usize;
        let sy1 = (sy0 + 1).min(src_h.saturating_sub(1));
        let wy1 = sy - sy0 as f32;
        let wy0 = 1.0 - wy1;
        let out_y = y0 + dy;
        for dx in 0..nw {
            let sx = ((dx as f32 + 0.5) * src_w as f32 / nw as f32 - 0.5)
                .clamp(0.0, (src_w.saturating_sub(1)) as f32);
            let sx0 = sx.floor() as usize;
            let sx1 = (sx0 + 1).min(src_w.saturating_sub(1));
            let wx1 = sx - sx0 as f32;
            let wx0 = 1.0 - wx1;

            let p00 = sample_rgb(sx0, sy0);
            let p10 = sample_rgb(sx1, sy0);
            let p01 = sample_rgb(sx0, sy1);
            let p11 = sample_rgb(sx1, sy1);
            let out_idx = out_y * dst_w + (x0 + dx);
            for ch in 0..3 {
                let top = p00[ch] as f32 * wx0 + p10[ch] as f32 * wx1;
                let bot = p01[ch] as f32 * wx0 + p11[ch] as f32 * wx1;
                buf[ch * plane + out_idx] = (top * wy0 + bot * wy1) * (1.0 / 255.0);
            }
            buf[3 * plane + out_idx] = 1.0;
        }
    }
    (buf, LetterboxSpec { nw, nh, x0, y0 })
}

/// Bilinear resize into a `[3, dst_h, dst_w]` CHW buffer (`R, G, B in [0, 1]`).
pub fn resize_rgb_3ch(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    mut sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
) -> Vec<f32> {
    let plane = dst_h * dst_w;
    let mut buf = vec![0.0f32; 3 * plane];
    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * src_h as f32 / dst_h as f32 - 0.5)
            .clamp(0.0, (src_h.saturating_sub(1)) as f32);
        let sy0 = sy.floor() as usize;
        let sy1 = (sy0 + 1).min(src_h.saturating_sub(1));
        let wy1 = sy - sy0 as f32;
        let wy0 = 1.0 - wy1;
        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * src_w as f32 / dst_w as f32 - 0.5)
                .clamp(0.0, (src_w.saturating_sub(1)) as f32);
            let sx0 = sx.floor() as usize;
            let sx1 = (sx0 + 1).min(src_w.saturating_sub(1));
            let wx1 = sx - sx0 as f32;
            let wx0 = 1.0 - wx1;
            let p00 = sample_rgb(sx0, sy0);
            let p10 = sample_rgb(sx1, sy0);
            let p01 = sample_rgb(sx0, sy1);
            let p11 = sample_rgb(sx1, sy1);
            let out_idx = dy * dst_w + dx;
            for ch in 0..3 {
                let top = p00[ch] as f32 * wx0 + p10[ch] as f32 * wx1;
                let bot = p01[ch] as f32 * wx0 + p11[ch] as f32 * wx1;
                buf[ch * plane + out_idx] = (top * wy0 + bot * wy1) * (1.0 / 255.0);
            }
        }
    }
    buf
}
