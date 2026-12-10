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

#[inline(always)]
fn relu_slice(slice: &mut [f32]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_max, f32x4_splat, v128_load, v128_store};
        let zero = f32x4_splat(0.0);
        let len = slice.len();
        let mut i = 0;
        let ptr = slice.as_mut_ptr();
        while i + 4 <= len {
            unsafe {
                let v = v128_load(ptr.add(i) as *const _);
                v128_store(ptr.add(i) as *mut _, f32x4_max(v, zero));
            }
            i += 4;
        }
        while i < len {
            if slice[i] < 0.0 {
                slice[i] = 0.0;
            }
            i += 1;
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for v in slice {
            if *v < 0.0 {
                *v = 0.0;
            }
        }
    }
}

/// Fused single-channel 3-tap horizontal convolution on interior pixels `1..w-1`
/// plus boundary pixels `0` and `w - 1`.
#[inline(always)]
fn add_3tap_row_1oc(o_row: &mut [f32], in_row: &[f32], w0: f32, w1: f32, w2: f32) {
    let w = o_row.len();
    if w == 0 {
        return;
    }
    if w == 1 {
        o_row[0] += w1 * in_row[0];
        return;
    }
    o_row[0] += w1 * in_row[0] + w2 * in_row[1];
    let mut x = 1;
    let end = w - 1;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_add, f32x4_mul, f32x4_splat, v128_load, v128_store};
        let vw0 = f32x4_splat(w0);
        let vw1 = f32x4_splat(w1);
        let vw2 = f32x4_splat(w2);
        let in_ptr = in_row.as_ptr();
        let o_ptr = o_row.as_mut_ptr();
        while x + 4 <= end {
            unsafe {
                let vl = v128_load(in_ptr.add(x - 1) as *const _);
                let vm = v128_load(in_ptr.add(x) as *const _);
                let vr = v128_load(in_ptr.add(x + 1) as *const _);
                let acc = v128_load(o_ptr.add(x) as *const _);
                let sum = f32x4_add(
                    acc,
                    f32x4_add(
                        f32x4_add(f32x4_mul(vw0, vl), f32x4_mul(vw1, vm)),
                        f32x4_mul(vw2, vr),
                    ),
                );
                v128_store(o_ptr.add(x) as *mut _, sum);
            }
            x += 4;
        }
    }
    while x < end {
        o_row[x] += w0 * in_row[x - 1] + w1 * in_row[x] + w2 * in_row[x + 1];
        x += 1;
    }
    o_row[end] += w0 * in_row[end - 1] + w1 * in_row[end];
}

/// Fused 4-output-channel 1x1 accumulation: `o_k[i] += w[k] * src[i]`.
#[inline(always)]
fn add_1x1_4oc(
    o0: &mut [f32],
    o1: &mut [f32],
    o2: &mut [f32],
    o3: &mut [f32],
    src: &[f32],
    w: [f32; 4],
) {
    let n = src.len();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let mut i = 0;
        use core::arch::wasm32::{f32x4_add, f32x4_mul, f32x4_splat, v128_load, v128_store};
        let vw0 = f32x4_splat(w[0]);
        let vw1 = f32x4_splat(w[1]);
        let vw2 = f32x4_splat(w[2]);
        let vw3 = f32x4_splat(w[3]);
        let sp = src.as_ptr();
        let p0 = o0.as_mut_ptr();
        let p1 = o1.as_mut_ptr();
        let p2 = o2.as_mut_ptr();
        let p3 = o3.as_mut_ptr();
        while i + 4 <= n {
            unsafe {
                let vs = v128_load(sp.add(i) as *const _);
                let a0 = v128_load(p0.add(i) as *const _);
                let a1 = v128_load(p1.add(i) as *const _);
                let a2 = v128_load(p2.add(i) as *const _);
                let a3 = v128_load(p3.add(i) as *const _);
                v128_store(p0.add(i) as *mut _, f32x4_add(a0, f32x4_mul(vw0, vs)));
                v128_store(p1.add(i) as *mut _, f32x4_add(a1, f32x4_mul(vw1, vs)));
                v128_store(p2.add(i) as *mut _, f32x4_add(a2, f32x4_mul(vw2, vs)));
                v128_store(p3.add(i) as *mut _, f32x4_add(a3, f32x4_mul(vw3, vs)));
            }
            i += 4;
        }
        while i < n {
            let s = src[i];
            o0[i] += w[0] * s;
            o1[i] += w[1] * s;
            o2[i] += w[2] * s;
            o3[i] += w[3] * s;
            i += 1;
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (w0, w1, w2, w3) = (w[0], w[1], w[2], w[3]);
        for j in 0..n {
            let s = src[j];
            o0[j] += w0 * s;
            o1[j] += w1 * s;
            o2[j] += w2 * s;
            o3[j] += w3 * s;
        }
    }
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
    if oh == 0 || ow == 0 || p.c_out == 0 {
        return vec![0.0f32; p.c_out * out_plane];
    }
    if ow >= 8 {
        let k_len = c_in * 9;
        let c_out = p.c_out;
        let rows: Vec<Vec<f32>> = (0..oh)
            .into_par_iter()
            .map(|oy| {
                let mut row_out = vec![0.0f32; c_out * ow];
                let mut col = vec![0.0f32; k_len * 8];
                let iy_c = (oy * 2) as isize;
                let mut ox = 0usize;
                while ox < ow {
                    let valid = (ow - ox).min(8);
                    let ox_start = if valid == 8 { ox } else { ow - 8 };
                    for ic in 0..c_in {
                        let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
                        let base_k = ic * 9;
                        for ky in 0..3isize {
                            let iy = iy_c + ky - 1;
                            let k_row = base_k + ky as usize * 3;
                            if iy < 0 || iy >= h as isize {
                                col[k_row * 8..(k_row + 3) * 8].fill(0.0);
                            } else {
                                let src_row = &in_c[iy as usize * w..(iy as usize + 1) * w];
                                for j in 0..8 {
                                    let ix = (ox_start + j) * 2;
                                    col[k_row * 8 + j] = if ix > 0 { src_row[ix - 1] } else { 0.0 };
                                    col[(k_row + 1) * 8 + j] = src_row[ix];
                                    col[(k_row + 2) * 8 + j] =
                                        if ix + 1 < w { src_row[ix + 1] } else { 0.0 };
                                }
                            }
                        }
                    }
                    let mut oc = 0usize;
                    while oc + 4 <= c_out {
                        let w0 = &p.w[oc * k_len..(oc + 1) * k_len];
                        let w1 = &p.w[(oc + 1) * k_len..(oc + 2) * k_len];
                        let w2 = &p.w[(oc + 2) * k_len..(oc + 3) * k_len];
                        let w3 = &p.w[(oc + 3) * k_len..(oc + 4) * k_len];
                        let (left, right) = row_out.split_at_mut((oc + 2) * ow);
                        let (r0, r1) = left[oc * ow..].split_at_mut(ow);
                        let (r2, r3) = right.split_at_mut(ow);
                        gemm_4x8(
                            w0,
                            w1,
                            w2,
                            w3,
                            &col,
                            k_len,
                            [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]],
                            true,
                            &mut r0[ox_start..ox_start + 8],
                            &mut r1[ox_start..ox_start + 8],
                            &mut r2[ox_start..ox_start + 8],
                            &mut r3[ox_start..ox_start + 8],
                        );
                        oc += 4;
                    }
                    while oc < c_out {
                        let wk = &p.w[oc * k_len..(oc + 1) * k_len];
                        gemm_1x8(
                            wk,
                            &col,
                            k_len,
                            p.b[oc],
                            true,
                            &mut row_out[oc * ow + ox_start..oc * ow + ox_start + 8],
                        );
                        oc += 1;
                    }
                    if valid < 8 {
                        break;
                    }
                    ox += 8;
                }
                row_out
            })
            .collect();
        let mut out = vec![0.0f32; c_out * out_plane];
        for (oy, row_out) in rows.iter().enumerate() {
            for oc in 0..c_out {
                out[oc * out_plane + oy * ow..oc * out_plane + (oy + 1) * ow]
                    .copy_from_slice(&row_out[oc * ow..(oc + 1) * ow]);
            }
        }
        return out;
    }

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
                        o_row[0] += w1 * in_row[0] + if w > 1 { w2 * in_row[1] } else { 0.0 };
                        for (ox, out_px) in o_row
                            .iter_mut()
                            .enumerate()
                            .take(ow.saturating_sub(1))
                            .skip(1)
                        {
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
            relu_slice(o_slice);
        });
    out
}

/// 4-output-channel x 8-column register-blocked GEMM microkernel with bias + optional ReLU.
/// `w0..w3` each have length `k_len`; `col` is packed row-major `[k_len, 8]`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn gemm_4x8(
    w0: &[f32],
    w1: &[f32],
    w2: &[f32],
    w3: &[f32],
    col: &[f32],
    k_len: usize,
    bias: [f32; 4],
    relu: bool,
    o0: &mut [f32],
    o1: &mut [f32],
    o2: &mut [f32],
    o3: &mut [f32],
) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, v128_load, v128_store,
        };
        let mut a0_l = f32x4_splat(bias[0]);
        let mut a0_h = a0_l;
        let mut a1_l = f32x4_splat(bias[1]);
        let mut a1_h = a1_l;
        let mut a2_l = f32x4_splat(bias[2]);
        let mut a2_h = a2_l;
        let mut a3_l = f32x4_splat(bias[3]);
        let mut a3_h = a3_l;

        let cp = col.as_ptr();
        let wp0 = w0.as_ptr();
        let wp1 = w1.as_ptr();
        let wp2 = w2.as_ptr();
        let wp3 = w3.as_ptr();

        for k in 0..k_len {
            unsafe {
                let row = cp.add(k * 8);
                let vl = v128_load(row as *const _);
                let vh = v128_load(row.add(4) as *const _);

                let vw0 = f32x4_splat(*wp0.add(k));
                a0_l = f32x4_add(a0_l, f32x4_mul(vw0, vl));
                a0_h = f32x4_add(a0_h, f32x4_mul(vw0, vh));

                let vw1 = f32x4_splat(*wp1.add(k));
                a1_l = f32x4_add(a1_l, f32x4_mul(vw1, vl));
                a1_h = f32x4_add(a1_h, f32x4_mul(vw1, vh));

                let vw2 = f32x4_splat(*wp2.add(k));
                a2_l = f32x4_add(a2_l, f32x4_mul(vw2, vl));
                a2_h = f32x4_add(a2_h, f32x4_mul(vw2, vh));

                let vw3 = f32x4_splat(*wp3.add(k));
                a3_l = f32x4_add(a3_l, f32x4_mul(vw3, vl));
                a3_h = f32x4_add(a3_h, f32x4_mul(vw3, vh));
            }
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
        }
        unsafe {
            v128_store(o0.as_mut_ptr() as *mut _, a0_l);
            v128_store(o0.as_mut_ptr().add(4) as *mut _, a0_h);
            v128_store(o1.as_mut_ptr() as *mut _, a1_l);
            v128_store(o1.as_mut_ptr().add(4) as *mut _, a1_h);
            v128_store(o2.as_mut_ptr() as *mut _, a2_l);
            v128_store(o2.as_mut_ptr().add(4) as *mut _, a2_h);
            v128_store(o3.as_mut_ptr() as *mut _, a3_l);
            v128_store(o3.as_mut_ptr().add(4) as *mut _, a3_h);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut a0 = [bias[0]; 8];
        let mut a1 = [bias[1]; 8];
        let mut a2 = [bias[2]; 8];
        let mut a3 = [bias[3]; 8];
        for k in 0..k_len {
            let c = &col[k * 8..k * 8 + 8];
            let v0 = w0[k];
            let v1 = w1[k];
            let v2 = w2[k];
            let v3 = w3[k];
            for j in 0..8 {
                let x = c[j];
                a0[j] += v0 * x;
                a1[j] += v1 * x;
                a2[j] += v2 * x;
                a3[j] += v3 * x;
            }
        }
        if relu {
            for j in 0..8 {
                if a0[j] < 0.0 {
                    a0[j] = 0.0;
                }
                if a1[j] < 0.0 {
                    a1[j] = 0.0;
                }
                if a2[j] < 0.0 {
                    a2[j] = 0.0;
                }
                if a3[j] < 0.0 {
                    a3[j] = 0.0;
                }
            }
        }
        o0[..8].copy_from_slice(&a0);
        o1[..8].copy_from_slice(&a1);
        o2[..8].copy_from_slice(&a2);
        o3[..8].copy_from_slice(&a3);
    }
}

/// 1-output-channel x 8-column GEMM microkernel for remainder output channels.
#[inline(always)]
fn gemm_1x8(w: &[f32], col: &[f32], k_len: usize, bias: f32, relu: bool, o: &mut [f32]) {
    let mut a = [bias; 8];
    for k in 0..k_len {
        let c = &col[k * 8..k * 8 + 8];
        let wk = w[k];
        for j in 0..8 {
            a[j] += wk * c[j];
        }
    }
    if relu {
        for v in &mut a {
            if *v < 0.0 {
                *v = 0.0;
            }
        }
    }
    o[..8].copy_from_slice(&a);
}

pub fn conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let plane = h * w;
    if h == 0 || w == 0 || p.c_out == 0 {
        return vec![0.0f32; p.c_out * plane];
    }
    // Row-wise im2col (8 columns per tile -> ~14-27 KB L1-resident) + 4x8 register-blocked GEMM.
    // Falls back to the direct 4-oc kernel only for tiny widths < 8.
    if w < 8 {
        let mut out = vec![0.0f32; p.c_out * plane];
        out.par_chunks_mut(plane)
            .enumerate()
            .for_each(|(oc, o_slice)| {
                for y in 0..h {
                    let o_row = &mut o_slice[y * w..(y + 1) * w];
                    o_row.fill(p.b[oc]);
                    for ic in 0..p.c_in {
                        let in_c = &input[ic * plane..(ic + 1) * plane];
                        let wb = (oc * p.c_in + ic) * 9;
                        if y > 0 {
                            add_3tap_row_1oc(
                                o_row,
                                &in_c[(y - 1) * w..y * w],
                                p.w[wb],
                                p.w[wb + 1],
                                p.w[wb + 2],
                            );
                        }
                        add_3tap_row_1oc(
                            o_row,
                            &in_c[y * w..(y + 1) * w],
                            p.w[wb + 3],
                            p.w[wb + 4],
                            p.w[wb + 5],
                        );
                        if y + 1 < h {
                            add_3tap_row_1oc(
                                o_row,
                                &in_c[(y + 1) * w..(y + 2) * w],
                                p.w[wb + 6],
                                p.w[wb + 7],
                                p.w[wb + 8],
                            );
                        }
                    }
                    relu_slice(o_row);
                }
            });
        return out;
    }

    let k_len = p.c_in * 9;
    let c_out = p.c_out;
    let rows: Vec<Vec<f32>> = (0..h)
        .into_par_iter()
        .map(|y| {
            let mut row_out = vec![0.0f32; c_out * w];
            let mut col = vec![0.0f32; k_len * 8];
            let mut x = 0usize;
            while x < w {
                let valid = (w - x).min(8);
                let x_start = if valid == 8 { x } else { w - 8 };
                // Pack 3x3 neighborhood for columns x_start..x_start+8 into col[k_len, 8].
                for ic in 0..p.c_in {
                    let in_c = &input[ic * plane..(ic + 1) * plane];
                    let base_k = ic * 9;
                    for ky in 0..3isize {
                        let iy = y as isize + ky - 1;
                        let k_row = base_k + ky as usize * 3;
                        if iy < 0 || iy >= h as isize {
                            col[k_row * 8..(k_row + 3) * 8].fill(0.0);
                        } else {
                            let src_row = &in_c[iy as usize * w..(iy as usize + 1) * w];
                            // kx = 0 (shifted left by 1)
                            let dst0 = &mut col[k_row * 8..(k_row + 1) * 8];
                            if x_start == 0 {
                                dst0[0] = 0.0;
                                dst0[1..8].copy_from_slice(&src_row[0..7]);
                            } else {
                                dst0.copy_from_slice(&src_row[x_start - 1..x_start + 7]);
                            }
                            // kx = 1 (center)
                            col[(k_row + 1) * 8..(k_row + 2) * 8]
                                .copy_from_slice(&src_row[x_start..x_start + 8]);
                            // kx = 2 (shifted right by 1)
                            let dst2 = &mut col[(k_row + 2) * 8..(k_row + 3) * 8];
                            if x_start + 8 == w {
                                dst2[0..7].copy_from_slice(&src_row[x_start + 1..w]);
                                dst2[7] = 0.0;
                            } else {
                                dst2.copy_from_slice(&src_row[x_start + 1..x_start + 9]);
                            }
                        }
                    }
                }

                let mut oc = 0usize;
                while oc + 4 <= c_out {
                    let w0 = &p.w[oc * k_len..(oc + 1) * k_len];
                    let w1 = &p.w[(oc + 1) * k_len..(oc + 2) * k_len];
                    let w2 = &p.w[(oc + 2) * k_len..(oc + 3) * k_len];
                    let w3 = &p.w[(oc + 3) * k_len..(oc + 4) * k_len];
                    let (left, right) = row_out.split_at_mut((oc + 2) * w);
                    let (r0, r1) = left[oc * w..].split_at_mut(w);
                    let (r2, r3) = right.split_at_mut(w);
                    gemm_4x8(
                        w0,
                        w1,
                        w2,
                        w3,
                        &col,
                        k_len,
                        [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]],
                        true,
                        &mut r0[x_start..x_start + 8],
                        &mut r1[x_start..x_start + 8],
                        &mut r2[x_start..x_start + 8],
                        &mut r3[x_start..x_start + 8],
                    );
                    oc += 4;
                }
                while oc < c_out {
                    let wk = &p.w[oc * k_len..(oc + 1) * k_len];
                    gemm_1x8(
                        wk,
                        &col,
                        k_len,
                        p.b[oc],
                        true,
                        &mut row_out[oc * w + x_start..oc * w + x_start + 8],
                    );
                    oc += 1;
                }
                if valid < 8 {
                    break;
                }
                x += 8;
            }
            row_out
        })
        .collect();

    let mut out = vec![0.0f32; c_out * plane];
    for (y, row_out) in rows.iter().enumerate() {
        for oc in 0..c_out {
            out[oc * plane + y * w..oc * plane + (y + 1) * w]
                .copy_from_slice(&row_out[oc * w..(oc + 1) * w]);
        }
    }
    out
}

pub fn dw_conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let plane = h * w;
    let mut out = vec![0.0f32; p.c_out * plane];
    out.par_chunks_mut(plane)
        .enumerate()
        .for_each(|(c, o_slice)| {
            let in_c = &input[c * plane..(c + 1) * plane];
            let wb = c * 9;
            let (w0, w1, w2) = (p.w[wb], p.w[wb + 1], p.w[wb + 2]);
            let (w3, w4, w5) = (p.w[wb + 3], p.w[wb + 4], p.w[wb + 5]);
            let (w6, w7, w8) = (p.w[wb + 6], p.w[wb + 7], p.w[wb + 8]);
            let bias = p.b[c];
            for y in 0..h {
                let o_row = &mut o_slice[y * w..(y + 1) * w];
                o_row.fill(bias);
                if y > 0 {
                    add_3tap_row_1oc(o_row, &in_c[(y - 1) * w..y * w], w0, w1, w2);
                }
                add_3tap_row_1oc(o_row, &in_c[y * w..(y + 1) * w], w3, w4, w5);
                if y + 1 < h {
                    add_3tap_row_1oc(o_row, &in_c[(y + 1) * w..(y + 2) * w], w6, w7, w8);
                }
                relu_slice(o_row);
            }
        });
    out
}

pub fn conv2d_1x1(input: &[f32], h: usize, w: usize, p: &ConvParams, relu: bool) -> Vec<f32> {
    let plane = h * w;
    let mut out = vec![0.0f32; p.c_out * plane];
    const TILE: usize = 512;
    out.par_chunks_mut(4 * plane)
        .enumerate()
        .for_each(|(block_idx, block)| {
            let oc_base = block_idx * 4;
            let count = (p.c_out - oc_base).min(4);
            if count == 4 {
                let (o0_all, rest) = block.split_at_mut(plane);
                let (o1_all, rest) = rest.split_at_mut(plane);
                let (o2_all, o3_all) = rest.split_at_mut(plane);
                let w0_row = &p.w[oc_base * p.c_in..(oc_base + 1) * p.c_in];
                let w1_row = &p.w[(oc_base + 1) * p.c_in..(oc_base + 2) * p.c_in];
                let w2_row = &p.w[(oc_base + 2) * p.c_in..(oc_base + 3) * p.c_in];
                let w3_row = &p.w[(oc_base + 3) * p.c_in..(oc_base + 4) * p.c_in];
                let mut offset = 0;
                while offset < plane {
                    let end = (offset + TILE).min(plane);
                    let o0 = &mut o0_all[offset..end];
                    let o1 = &mut o1_all[offset..end];
                    let o2 = &mut o2_all[offset..end];
                    let o3 = &mut o3_all[offset..end];
                    o0.fill(p.b[oc_base]);
                    o1.fill(p.b[oc_base + 1]);
                    o2.fill(p.b[oc_base + 2]);
                    o3.fill(p.b[oc_base + 3]);
                    for ic in 0..p.c_in {
                        let src = &input[ic * plane + offset..ic * plane + end];
                        add_1x1_4oc(
                            o0,
                            o1,
                            o2,
                            o3,
                            src,
                            [w0_row[ic], w1_row[ic], w2_row[ic], w3_row[ic]],
                        );
                    }
                    if relu {
                        relu_slice(o0);
                        relu_slice(o1);
                        relu_slice(o2);
                        relu_slice(o3);
                    }
                    offset = end;
                }
            } else {
                for k in 0..count {
                    let oc = oc_base + k;
                    let o_slice = &mut block[k * plane..(k + 1) * plane];
                    o_slice.fill(p.b[oc]);
                    let w_row = &p.w[oc * p.c_in..(oc + 1) * p.c_in];
                    for (ic, &weight) in w_row.iter().enumerate() {
                        let in_c = &input[ic * plane..(ic + 1) * plane];
                        for (dst, &src) in o_slice.iter_mut().zip(in_c.iter()) {
                            *dst += weight * src;
                        }
                    }
                    if relu {
                        relu_slice(o_slice);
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
