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
#[cfg(all(
    feature = "wasm-simd-oracle",
    target_arch = "wasm32",
    target_os = "unknown"
))]
mod wasm_simd_oracle;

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
            if slice[i] <= 0.0 {
                slice[i] = 0.0;
            }
            i += 1;
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for v in slice {
            if *v <= 0.0 {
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

/// Raw CHW output pointer shared across parallel row tasks.
///
/// Callers guarantee each parallel task writes exclusively to its own row `y` across
/// channels `0..c_out`, so all `[oc * plane + y * w .. + w]` slices are disjoint.
#[derive(Clone, Copy)]
struct ChwOutPtr(*mut f32);

unsafe impl Send for ChwOutPtr {}
unsafe impl Sync for ChwOutPtr {}

impl ChwOutPtr {
    #[inline(always)]
    fn as_ptr(self) -> *mut f32 {
        self.0
    }
}

#[inline(always)]
fn pack_s2_row<const TW: usize>(
    src_row: &[f32],
    ix_start: usize,
    interior_x: bool,
    dst: &mut [f32],
) {
    if interior_x {
        let src = &src_row[ix_start - 1..ix_start + TW * 2];
        for j in 0..TW {
            dst[j] = src[j * 2];
            dst[TW + j] = src[j * 2 + 1];
            dst[TW * 2 + j] = src[j * 2 + 2];
        }
    } else {
        let w = src_row.len();
        for j in 0..TW {
            let ix = ix_start + j * 2;
            dst[j] = if ix > 0 { src_row[ix - 1] } else { 0.0 };
            dst[TW + j] = src_row[ix];
            dst[TW * 2 + j] = if ix + 1 < w { src_row[ix + 1] } else { 0.0 };
        }
    }
}

#[inline(always)]
fn pack_3x3_s2_tile<const TW: usize>(
    input: &[f32],
    c_in: usize,
    h: usize,
    w: usize,
    oy: usize,
    ox_start: usize,
    col: &mut [f32],
) {
    let in_plane = h * w;
    let has_top = oy > 0;
    let has_bot = oy * 2 + 1 < h;
    let ix_start = ox_start * 2;
    let interior_x = ix_start > 0 && ix_start + TW * 2 - 1 < w;
    for ic in 0..c_in {
        let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
        let base_k = ic * 9;
        if !has_top {
            col[base_k * TW..(base_k + 3) * TW].fill(0.0);
        } else {
            pack_s2_row::<TW>(
                &in_c[(oy * 2 - 1) * w..(oy * 2) * w],
                ix_start,
                interior_x,
                &mut col[base_k * TW..(base_k + 3) * TW],
            );
        }
        pack_s2_row::<TW>(
            &in_c[(oy * 2) * w..(oy * 2 + 1) * w],
            ix_start,
            interior_x,
            &mut col[(base_k + 3) * TW..(base_k + 6) * TW],
        );
        if !has_bot {
            col[(base_k + 6) * TW..(base_k + 9) * TW].fill(0.0);
        } else {
            pack_s2_row::<TW>(
                &in_c[(oy * 2 + 1) * w..(oy * 2 + 2) * w],
                ix_start,
                interior_x,
                &mut col[(base_k + 6) * TW..(base_k + 9) * TW],
            );
        }
    }
}

#[inline(always)]
fn pack_s1_row<const TW: usize>(
    src_row: &[f32],
    x_start: usize,
    at_left: bool,
    at_right: bool,
    dst: &mut [f32],
) {
    if !at_left && !at_right {
        let src = &src_row[x_start - 1..x_start + TW + 1];
        dst[0..TW].copy_from_slice(&src[0..TW]);
        dst[TW..TW * 2].copy_from_slice(&src[1..TW + 1]);
        dst[TW * 2..TW * 3].copy_from_slice(&src[2..TW + 2]);
    } else {
        if at_left {
            dst[0] = 0.0;
            dst[1..TW].copy_from_slice(&src_row[0..TW - 1]);
        } else {
            dst[0..TW].copy_from_slice(&src_row[x_start - 1..x_start + TW - 1]);
        }
        dst[TW..TW * 2].copy_from_slice(&src_row[x_start..x_start + TW]);
        if at_right {
            dst[TW * 2..TW * 3 - 1].copy_from_slice(&src_row[x_start + 1..x_start + TW]);
            dst[TW * 3 - 1] = 0.0;
        } else {
            dst[TW * 2..TW * 3].copy_from_slice(&src_row[x_start + 1..x_start + TW + 1]);
        }
    }
}

#[inline(always)]
fn pack_3x3_s1_tile<const TW: usize>(
    input: &[f32],
    c_in: usize,
    h: usize,
    w: usize,
    y: usize,
    x_start: usize,
    col: &mut [f32],
) {
    let plane = h * w;
    let has_top = y > 0;
    let has_bot = y + 1 < h;
    let at_left = x_start == 0;
    let at_right = x_start + TW == w;
    for ic in 0..c_in {
        let in_c = &input[ic * plane..(ic + 1) * plane];
        let base_k = ic * 9;
        if !has_top {
            col[base_k * TW..(base_k + 3) * TW].fill(0.0);
        } else {
            pack_s1_row::<TW>(
                &in_c[(y - 1) * w..y * w],
                x_start,
                at_left,
                at_right,
                &mut col[base_k * TW..(base_k + 3) * TW],
            );
        }
        pack_s1_row::<TW>(
            &in_c[y * w..(y + 1) * w],
            x_start,
            at_left,
            at_right,
            &mut col[(base_k + 3) * TW..(base_k + 6) * TW],
        );
        if !has_bot {
            col[(base_k + 6) * TW..(base_k + 9) * TW].fill(0.0);
        } else {
            pack_s1_row::<TW>(
                &in_c[(y + 1) * w..(y + 2) * w],
                x_start,
                at_left,
                at_right,
                &mut col[(base_k + 6) * TW..(base_k + 9) * TW],
            );
        }
    }
}

/// Dispatches 4x16 + 1x16 GEMM for one 16-column tile directly into CHW output `out_ptr`.
///
/// # Safety
/// The caller must guarantee that for `row_offset` and `out_plane`, all slices
/// `[oc * out_plane + row_offset .. + 16]` for `0 <= oc < p.c_out` lie within the
/// allocation of `out_ptr` and are not accessed by any other thread.
#[inline(always)]
unsafe fn gemm_tile_16_to_chw(
    p: &ConvParams,
    col: &[f32],
    k_len: usize,
    out_ptr: ChwOutPtr,
    out_plane: usize,
    row_offset: usize,
) {
    let base = out_ptr.as_ptr();
    let c_out = p.c_out;
    let mut oc = 0usize;
    while oc + 4 <= c_out {
        let w0 = &p.w[oc * k_len..(oc + 1) * k_len];
        let w1 = &p.w[(oc + 1) * k_len..(oc + 2) * k_len];
        let w2 = &p.w[(oc + 2) * k_len..(oc + 3) * k_len];
        let w3 = &p.w[(oc + 3) * k_len..(oc + 4) * k_len];
        let o0 = std::slice::from_raw_parts_mut(base.add(oc * out_plane + row_offset), 16);
        let o1 = std::slice::from_raw_parts_mut(base.add((oc + 1) * out_plane + row_offset), 16);
        let o2 = std::slice::from_raw_parts_mut(base.add((oc + 2) * out_plane + row_offset), 16);
        let o3 = std::slice::from_raw_parts_mut(base.add((oc + 3) * out_plane + row_offset), 16);
        gemm_4x16(
            w0,
            w1,
            w2,
            w3,
            col,
            k_len,
            [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]],
            true,
            o0,
            o1,
            o2,
            o3,
        );
        oc += 4;
    }
    while oc < c_out {
        let wk = &p.w[oc * k_len..(oc + 1) * k_len];
        let o = std::slice::from_raw_parts_mut(base.add(oc * out_plane + row_offset), 16);
        gemm_1x16(wk, col, k_len, p.b[oc], true, o);
        oc += 1;
    }
}

/// Dispatches 4x8 + 1x8 GEMM for one 8-column tile directly into CHW output `out_ptr`.
///
/// # Safety
/// The caller must guarantee that for `row_offset` and `out_plane`, all slices
/// `[oc * out_plane + row_offset .. + 8]` for `0 <= oc < p.c_out` lie within the
/// allocation of `out_ptr` and are not accessed by any other thread.
#[inline(always)]
unsafe fn gemm_tile_8_to_chw(
    p: &ConvParams,
    col: &[f32],
    k_len: usize,
    out_ptr: ChwOutPtr,
    out_plane: usize,
    row_offset: usize,
) {
    let base = out_ptr.as_ptr();
    let c_out = p.c_out;
    let mut oc = 0usize;
    while oc + 4 <= c_out {
        let w0 = &p.w[oc * k_len..(oc + 1) * k_len];
        let w1 = &p.w[(oc + 1) * k_len..(oc + 2) * k_len];
        let w2 = &p.w[(oc + 2) * k_len..(oc + 3) * k_len];
        let w3 = &p.w[(oc + 3) * k_len..(oc + 4) * k_len];
        let o0 = std::slice::from_raw_parts_mut(base.add(oc * out_plane + row_offset), 8);
        let o1 = std::slice::from_raw_parts_mut(base.add((oc + 1) * out_plane + row_offset), 8);
        let o2 = std::slice::from_raw_parts_mut(base.add((oc + 2) * out_plane + row_offset), 8);
        let o3 = std::slice::from_raw_parts_mut(base.add((oc + 3) * out_plane + row_offset), 8);
        gemm_4x8(
            w0,
            w1,
            w2,
            w3,
            col,
            k_len,
            [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]],
            true,
            o0,
            o1,
            o2,
            o3,
        );
        oc += 4;
    }
    while oc < c_out {
        let wk = &p.w[oc * k_len..(oc + 1) * k_len];
        let o = std::slice::from_raw_parts_mut(base.add(oc * out_plane + row_offset), 8);
        gemm_1x8(wk, col, k_len, p.b[oc], true, o);
        oc += 1;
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
    let out_plane = oh
        .checked_mul(ow)
        .expect("conv2d_3x3_s2 out_plane overflow");
    let in_plane = h.checked_mul(w).expect("conv2d_3x3_s2 in_plane overflow");
    let out_len = p
        .c_out
        .checked_mul(out_plane)
        .expect("conv2d_3x3_s2 out_len overflow");
    if oh == 0 || ow == 0 || p.c_out == 0 {
        return vec![0.0f32; out_len];
    }
    if ow >= 8 {
        let k_len = c_in.checked_mul(9).expect("conv2d_3x3_s2 k_len overflow");
        let c_out = p.c_out;
        let in_len = c_in
            .checked_mul(in_plane)
            .expect("conv2d_3x3_s2 in_len overflow");
        let w_len = c_out
            .checked_mul(k_len)
            .expect("conv2d_3x3_s2 weight len overflow");
        let col_len = k_len
            .checked_mul(if ow >= 16 { 16 } else { 8 })
            .expect("conv2d_3x3_s2 col_len overflow");
        assert!(input.len() >= in_len);
        assert!(p.w.len() >= w_len);
        assert!(p.b.len() >= c_out);
        let mut out = vec![0.0f32; out_len];
        let out_ptr = ChwOutPtr(out.as_mut_ptr());
        (0..oh).into_par_iter().for_each_init(
            || vec![0.0f32; col_len],
            |col, oy| {
                let row_base = oy * ow;
                let mut ox = 0usize;
                while ox + 16 <= ow {
                    let tile = &mut col[..k_len * 16];
                    pack_3x3_s2_tile::<16>(input, c_in, h, w, oy, ox, tile);
                    // SAFETY: `oy` is unique to this task, `ox + 16 <= ow`,
                    // and `out` has length `c_out * out_plane`.
                    unsafe {
                        gemm_tile_16_to_chw(p, tile, k_len, out_ptr, out_plane, row_base + ox);
                    }
                    ox += 16;
                }
                if ox + 8 <= ow {
                    let tile = &mut col[..k_len * 8];
                    pack_3x3_s2_tile::<8>(input, c_in, h, w, oy, ox, tile);
                    // SAFETY: `oy` is unique to this task, `ox + 8 <= ow`,
                    // and `out` has length `c_out * out_plane`.
                    unsafe {
                        gemm_tile_8_to_chw(p, tile, k_len, out_ptr, out_plane, row_base + ox);
                    }
                    ox += 8;
                }
                if ox < ow {
                    let ox_start = ow - 8;
                    let tile = &mut col[..k_len * 8];
                    pack_3x3_s2_tile::<8>(input, c_in, h, w, oy, ox_start, tile);
                    // SAFETY: `oy` is unique to this task, `ox_start + 8 == ow`,
                    // and `out` has length `c_out * out_plane`.
                    unsafe {
                        gemm_tile_8_to_chw(p, tile, k_len, out_ptr, out_plane, row_base + ox_start);
                    }
                }
            },
        );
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

/// 4-output-channel x 16-column register-blocked GEMM microkernel with bias + optional ReLU.
/// `w0..w3` each have length `k_len`; `col` is packed row-major `[k_len, 16]`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn gemm_4x16(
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
        assert!(
            w0.len() >= k_len
                && w1.len() >= k_len
                && w2.len() >= k_len
                && w3.len() >= k_len
                && col.len() >= k_len * 16
                && o0.len() >= 16
                && o1.len() >= 16
                && o2.len() >= 16
                && o3.len() >= 16
        );
        let mut a0_0 = f32x4_splat(bias[0]);
        let mut a0_1 = a0_0;
        let mut a0_2 = a0_0;
        let mut a0_3 = a0_0;
        let mut a1_0 = f32x4_splat(bias[1]);
        let mut a1_1 = a1_0;
        let mut a1_2 = a1_0;
        let mut a1_3 = a1_0;
        let mut a2_0 = f32x4_splat(bias[2]);
        let mut a2_1 = a2_0;
        let mut a2_2 = a2_0;
        let mut a2_3 = a2_0;
        let mut a3_0 = f32x4_splat(bias[3]);
        let mut a3_1 = a3_0;
        let mut a3_2 = a3_0;
        let mut a3_3 = a3_0;

        let cp = col.as_ptr();
        let wp0 = w0.as_ptr();
        let wp1 = w1.as_ptr();
        let wp2 = w2.as_ptr();
        let wp3 = w3.as_ptr();

        for k in 0..k_len {
            unsafe {
                let row = cp.add(k * 16);
                let v0 = v128_load(row as *const _);
                let v1 = v128_load(row.add(4) as *const _);
                let v2 = v128_load(row.add(8) as *const _);
                let v3 = v128_load(row.add(12) as *const _);

                let vw0 = f32x4_splat(*wp0.add(k));
                a0_0 = f32x4_add(a0_0, f32x4_mul(vw0, v0));
                a0_1 = f32x4_add(a0_1, f32x4_mul(vw0, v1));
                a0_2 = f32x4_add(a0_2, f32x4_mul(vw0, v2));
                a0_3 = f32x4_add(a0_3, f32x4_mul(vw0, v3));

                let vw1 = f32x4_splat(*wp1.add(k));
                a1_0 = f32x4_add(a1_0, f32x4_mul(vw1, v0));
                a1_1 = f32x4_add(a1_1, f32x4_mul(vw1, v1));
                a1_2 = f32x4_add(a1_2, f32x4_mul(vw1, v2));
                a1_3 = f32x4_add(a1_3, f32x4_mul(vw1, v3));

                let vw2 = f32x4_splat(*wp2.add(k));
                a2_0 = f32x4_add(a2_0, f32x4_mul(vw2, v0));
                a2_1 = f32x4_add(a2_1, f32x4_mul(vw2, v1));
                a2_2 = f32x4_add(a2_2, f32x4_mul(vw2, v2));
                a2_3 = f32x4_add(a2_3, f32x4_mul(vw2, v3));

                let vw3 = f32x4_splat(*wp3.add(k));
                a3_0 = f32x4_add(a3_0, f32x4_mul(vw3, v0));
                a3_1 = f32x4_add(a3_1, f32x4_mul(vw3, v1));
                a3_2 = f32x4_add(a3_2, f32x4_mul(vw3, v2));
                a3_3 = f32x4_add(a3_3, f32x4_mul(vw3, v3));
            }
        }
        if relu {
            let z = f32x4_splat(0.0);
            a0_0 = f32x4_max(a0_0, z);
            a0_1 = f32x4_max(a0_1, z);
            a0_2 = f32x4_max(a0_2, z);
            a0_3 = f32x4_max(a0_3, z);
            a1_0 = f32x4_max(a1_0, z);
            a1_1 = f32x4_max(a1_1, z);
            a1_2 = f32x4_max(a1_2, z);
            a1_3 = f32x4_max(a1_3, z);
            a2_0 = f32x4_max(a2_0, z);
            a2_1 = f32x4_max(a2_1, z);
            a2_2 = f32x4_max(a2_2, z);
            a2_3 = f32x4_max(a2_3, z);
            a3_0 = f32x4_max(a3_0, z);
            a3_1 = f32x4_max(a3_1, z);
            a3_2 = f32x4_max(a3_2, z);
            a3_3 = f32x4_max(a3_3, z);
        }
        unsafe {
            let p0 = o0.as_mut_ptr();
            v128_store(p0 as *mut _, a0_0);
            v128_store(p0.add(4) as *mut _, a0_1);
            v128_store(p0.add(8) as *mut _, a0_2);
            v128_store(p0.add(12) as *mut _, a0_3);
            let p1 = o1.as_mut_ptr();
            v128_store(p1 as *mut _, a1_0);
            v128_store(p1.add(4) as *mut _, a1_1);
            v128_store(p1.add(8) as *mut _, a1_2);
            v128_store(p1.add(12) as *mut _, a1_3);
            let p2 = o2.as_mut_ptr();
            v128_store(p2 as *mut _, a2_0);
            v128_store(p2.add(4) as *mut _, a2_1);
            v128_store(p2.add(8) as *mut _, a2_2);
            v128_store(p2.add(12) as *mut _, a2_3);
            let p3 = o3.as_mut_ptr();
            v128_store(p3 as *mut _, a3_0);
            v128_store(p3.add(4) as *mut _, a3_1);
            v128_store(p3.add(8) as *mut _, a3_2);
            v128_store(p3.add(12) as *mut _, a3_3);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut a0 = [bias[0]; 16];
        let mut a1 = [bias[1]; 16];
        let mut a2 = [bias[2]; 16];
        let mut a3 = [bias[3]; 16];
        for k in 0..k_len {
            let c = &col[k * 16..k * 16 + 16];
            let v0 = w0[k];
            let v1 = w1[k];
            let v2 = w2[k];
            let v3 = w3[k];
            for j in 0..16 {
                let x = c[j];
                a0[j] += v0 * x;
                a1[j] += v1 * x;
                a2[j] += v2 * x;
                a3[j] += v3 * x;
            }
        }
        if relu {
            for j in 0..16 {
                if a0[j] <= 0.0 {
                    a0[j] = 0.0;
                }
                if a1[j] <= 0.0 {
                    a1[j] = 0.0;
                }
                if a2[j] <= 0.0 {
                    a2[j] = 0.0;
                }
                if a3[j] <= 0.0 {
                    a3[j] = 0.0;
                }
            }
        }
        o0[..16].copy_from_slice(&a0);
        o1[..16].copy_from_slice(&a1);
        o2[..16].copy_from_slice(&a2);
        o3[..16].copy_from_slice(&a3);
    }
}

/// 1-output-channel x 16-column GEMM microkernel for remainder output channels.
#[inline(always)]
fn gemm_1x16(w: &[f32], col: &[f32], k_len: usize, bias: f32, relu: bool, o: &mut [f32]) {
    let mut a = [bias; 16];
    for k in 0..k_len {
        let c = &col[k * 16..k * 16 + 16];
        let wk = w[k];
        for j in 0..16 {
            a[j] += wk * c[j];
        }
    }
    if relu {
        for v in &mut a {
            if *v <= 0.0 {
                *v = 0.0;
            }
        }
    }
    o[..16].copy_from_slice(&a);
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
                if a0[j] <= 0.0 {
                    a0[j] = 0.0;
                }
                if a1[j] <= 0.0 {
                    a1[j] = 0.0;
                }
                if a2[j] <= 0.0 {
                    a2[j] = 0.0;
                }
                if a3[j] <= 0.0 {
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
            if *v <= 0.0 {
                *v = 0.0;
            }
        }
    }
    o[..8].copy_from_slice(&a);
}

pub fn conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let plane = h.checked_mul(w).expect("conv2d_3x3_s1 plane overflow");
    let out_len = p
        .c_out
        .checked_mul(plane)
        .expect("conv2d_3x3_s1 out_len overflow");
    if h == 0 || w == 0 || p.c_out == 0 {
        return vec![0.0f32; out_len];
    }
    // Row-wise im2col (8 columns per tile -> ~14-27 KB L1-resident) + 4x8 register-blocked GEMM.
    // Falls back to the direct 4-oc kernel only for tiny widths < 8.
    if w < 8 {
        let mut out = vec![0.0f32; out_len];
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

    let k_len = p.c_in.checked_mul(9).expect("conv2d_3x3_s1 k_len overflow");
    let c_out = p.c_out;
    let in_len = p
        .c_in
        .checked_mul(plane)
        .expect("conv2d_3x3_s1 in_len overflow");
    let w_len = c_out
        .checked_mul(k_len)
        .expect("conv2d_3x3_s1 weight len overflow");
    let col_len = k_len
        .checked_mul(if w >= 16 { 16 } else { 8 })
        .expect("conv2d_3x3_s1 col_len overflow");
    assert!(input.len() >= in_len);
    assert!(p.w.len() >= w_len);
    assert!(p.b.len() >= c_out);
    let mut out = vec![0.0f32; out_len];
    let out_ptr = ChwOutPtr(out.as_mut_ptr());
    (0..h).into_par_iter().for_each_init(
        || vec![0.0f32; col_len],
        |col, y| {
            let row_base = y * w;
            let mut x = 0usize;
            while x + 16 <= w {
                let tile = &mut col[..k_len * 16];
                pack_3x3_s1_tile::<16>(input, p.c_in, h, w, y, x, tile);
                // SAFETY: `y` is unique to this task, `x + 16 <= w`,
                // and `out` has length `c_out * plane`.
                unsafe {
                    gemm_tile_16_to_chw(p, tile, k_len, out_ptr, plane, row_base + x);
                }
                x += 16;
            }
            if x + 8 <= w {
                let tile = &mut col[..k_len * 8];
                pack_3x3_s1_tile::<8>(input, p.c_in, h, w, y, x, tile);
                // SAFETY: `y` is unique to this task, `x + 8 <= w`,
                // and `out` has length `c_out * plane`.
                unsafe {
                    gemm_tile_8_to_chw(p, tile, k_len, out_ptr, plane, row_base + x);
                }
                x += 8;
            }
            if x < w {
                let x_start = w - 8;
                let tile = &mut col[..k_len * 8];
                pack_3x3_s1_tile::<8>(input, p.c_in, h, w, y, x_start, tile);
                // SAFETY: `y` is unique to this task, `x_start + 8 == w`,
                // and `out` has length `c_out * plane`.
                unsafe {
                    gemm_tile_8_to_chw(p, tile, k_len, out_ptr, plane, row_base + x_start);
                }
            }
        },
    );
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

/// Register-accumulated 4-output-channel x 8-spatial-element 1x1 convolution microkernel.
/// Keeps 4 output channels x 8 spatial lanes in registers across the ascending `ic` loop,
/// storing once after optional ReLU with exact IEEE f32 semantics.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn conv1x1_4oc_8px(
    input: &[f32],
    c_in: usize,
    plane: usize,
    offset: usize,
    w0: &[f32],
    w1: &[f32],
    w2: &[f32],
    w3: &[f32],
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
        assert!(
            offset + 8 <= plane
                && input.len() >= c_in.saturating_mul(plane)
                && w0.len() >= c_in
                && w1.len() >= c_in
                && w2.len() >= c_in
                && w3.len() >= c_in
                && o0.len() >= 8
                && o1.len() >= 8
                && o2.len() >= 8
                && o3.len() >= 8
        );
        let mut a0_l = f32x4_splat(bias[0]);
        let mut a0_h = a0_l;
        let mut a1_l = f32x4_splat(bias[1]);
        let mut a1_h = a1_l;
        let mut a2_l = f32x4_splat(bias[2]);
        let mut a2_h = a2_l;
        let mut a3_l = f32x4_splat(bias[3]);
        let mut a3_h = a3_l;

        let in_ptr = input.as_ptr();
        let wp0 = w0.as_ptr();
        let wp1 = w1.as_ptr();
        let wp2 = w2.as_ptr();
        let wp3 = w3.as_ptr();

        for ic in 0..c_in {
            unsafe {
                let sp = in_ptr.add(ic * plane + offset);
                let vl = v128_load(sp as *const _);
                let vh = v128_load(sp.add(4) as *const _);

                let vw0 = f32x4_splat(*wp0.add(ic));
                a0_l = f32x4_add(a0_l, f32x4_mul(vw0, vl));
                a0_h = f32x4_add(a0_h, f32x4_mul(vw0, vh));

                let vw1 = f32x4_splat(*wp1.add(ic));
                a1_l = f32x4_add(a1_l, f32x4_mul(vw1, vl));
                a1_h = f32x4_add(a1_h, f32x4_mul(vw1, vh));

                let vw2 = f32x4_splat(*wp2.add(ic));
                a2_l = f32x4_add(a2_l, f32x4_mul(vw2, vl));
                a2_h = f32x4_add(a2_h, f32x4_mul(vw2, vh));

                let vw3 = f32x4_splat(*wp3.add(ic));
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
        for ic in 0..c_in {
            let src = &input[ic * plane + offset..ic * plane + offset + 8];
            let v0 = w0[ic];
            let v1 = w1[ic];
            let v2 = w2[ic];
            let v3 = w3[ic];
            for j in 0..8 {
                let s = src[j];
                a0[j] += v0 * s;
                a1[j] += v1 * s;
                a2[j] += v2 * s;
                a3[j] += v3 * s;
            }
        }
        if relu {
            for j in 0..8 {
                if a0[j] <= 0.0 {
                    a0[j] = 0.0;
                }
                if a1[j] <= 0.0 {
                    a1[j] = 0.0;
                }
                if a2[j] <= 0.0 {
                    a2[j] = 0.0;
                }
                if a3[j] <= 0.0 {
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

pub fn conv2d_1x1(input: &[f32], h: usize, w: usize, p: &ConvParams, relu: bool) -> Vec<f32> {
    let plane = h * w;
    if plane == 0 || p.c_out == 0 {
        return Vec::new();
    }
    let mut out = vec![0.0f32; p.c_out * plane];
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
                let bias = [
                    p.b[oc_base],
                    p.b[oc_base + 1],
                    p.b[oc_base + 2],
                    p.b[oc_base + 3],
                ];
                let mut offset = 0usize;
                while offset + 8 <= plane {
                    conv1x1_4oc_8px(
                        input,
                        p.c_in,
                        plane,
                        offset,
                        w0_row,
                        w1_row,
                        w2_row,
                        w3_row,
                        bias,
                        relu,
                        &mut o0_all[offset..offset + 8],
                        &mut o1_all[offset..offset + 8],
                        &mut o2_all[offset..offset + 8],
                        &mut o3_all[offset..offset + 8],
                    );
                    offset += 8;
                }
                if offset < plane {
                    let o0 = &mut o0_all[offset..plane];
                    let o1 = &mut o1_all[offset..plane];
                    let o2 = &mut o2_all[offset..plane];
                    let o3 = &mut o3_all[offset..plane];
                    o0.fill(bias[0]);
                    o1.fill(bias[1]);
                    o2.fill(bias[2]);
                    o3.fill(bias[3]);
                    for ic in 0..p.c_in {
                        let src = &input[ic * plane + offset..ic * plane + plane];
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
            if *dst <= 0.0 {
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

#[derive(Clone, Copy)]
struct BilinearTap {
    i0: usize,
    i1: usize,
    w0: f32,
    w1: f32,
}

#[inline]
fn build_resize_taps(src_len: usize, dst_len: usize) -> Vec<BilinearTap> {
    let mut taps = Vec::with_capacity(dst_len);
    let max_idx = src_len.saturating_sub(1);
    let max_f = max_idx as f32;
    let src_f = src_len as f32;
    let dst_f = dst_len as f32;
    for d in 0..dst_len {
        let s = ((d as f32 + 0.5) * src_f / dst_f - 0.5).clamp(0.0, max_f);
        let i0 = s.floor() as usize;
        let i1 = (i0 + 1).min(max_idx);
        let w1 = s - i0 as f32;
        let w0 = 1.0 - w1;
        taps.push(BilinearTap { i0, i1, w0, w1 });
    }
    taps
}

/// Exact bilinear 2x upsampling matching PyTorch `align_corners=False`,
/// writing directly into `out[..c * (h * 2) * (w * 2)]`.
pub fn upsample_bilinear_2x_into(input: &[f32], c: usize, h: usize, w: usize, out: &mut [f32]) {
    let oh = h * 2;
    let ow = w * 2;
    let in_plane = h * w;
    let out_plane = oh * ow;
    if c == 0 || in_plane == 0 {
        return;
    }
    let mut x_taps = Vec::with_capacity(ow);
    for ox in 0..ow {
        let sx = ((ox as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (w - 1) as f32);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let wx1 = sx - x0 as f32;
        let wx0 = 1.0 - wx1;
        x_taps.push(BilinearTap {
            i0: x0,
            i1: x1,
            w0: wx0,
            w1: wx1,
        });
    }
    let mut y_taps = Vec::with_capacity(oh);
    for oy in 0..oh {
        let sy = ((oy as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let wy1 = sy - y0 as f32;
        let wy0 = 1.0 - wy1;
        y_taps.push(BilinearTap {
            i0: y0,
            i1: y1,
            w0: wy0,
            w1: wy1,
        });
    }
    for ch in 0..c {
        let src = &input[ch * in_plane..(ch + 1) * in_plane];
        let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
        for (oy, yt) in y_taps.iter().enumerate() {
            let r0 = &src[yt.i0 * w..(yt.i0 + 1) * w];
            let r1 = &src[yt.i1 * w..(yt.i1 + 1) * w];
            let o_row = &mut dst[oy * ow..(oy + 1) * ow];
            let wy0 = yt.w0;
            let wy1 = yt.w1;
            for (dst_px, xt) in o_row.iter_mut().zip(x_taps.iter()) {
                let top = r0[xt.i0] * xt.w0 + r0[xt.i1] * xt.w1;
                let bot = r1[xt.i0] * xt.w0 + r1[xt.i1] * xt.w1;
                *dst_px = top * wy0 + bot * wy1;
            }
        }
    }
}

/// Exact bilinear 2x upsampling matching PyTorch `align_corners=False`.
pub fn upsample_bilinear_2x(input: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; c * (h * 2) * (w * 2)];
    upsample_bilinear_2x_into(input, c, h, w, &mut out);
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
    let up_h = low_h * 2;
    let up_w = low_w * 2;
    let up_len = stage.up.c_out * up_h * up_w;
    let mut cat = vec![0.0f32; up_len + skip.len()];
    upsample_bilinear_2x_into(&proj, stage.up.c_out, low_h, low_w, &mut cat[..up_len]);
    drop(proj);
    cat[up_len..].copy_from_slice(skip);
    let fused = conv2d_3x3_s1_relu(&cat, up_h, up_w, &stage.conv);
    drop(cat);
    ds_block(&fused, up_h, up_w, &stage.ds)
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
            if *v <= 0.0 {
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
        if relu && acc <= 0.0 {
            acc = 0.0;
        }
        out.push(acc);
    }
    out
}

#[inline]
fn compute_letterbox_spec(src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> LetterboxSpec {
    let scale = (dst_w as f32 / src_w.max(1) as f32).min(dst_h as f32 / src_h.max(1) as f32);
    let nw = ((src_w as f32 * scale).round() as usize).clamp(1, dst_w);
    let nh = ((src_h as f32 * scale).round() as usize).clamp(1, dst_h);
    let x0 = (dst_w - nw) / 2;
    let y0 = (dst_h - nh) / 2;
    LetterboxSpec { nw, nh, x0, y0 }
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
    let spec = compute_letterbox_spec(src_w, src_h, dst_w, dst_h);
    let plane = dst_h * dst_w;
    let mut buf = vec![0.0f32; 4 * plane];
    let x_taps = build_resize_taps(src_w, spec.nw);
    let max_y = src_h.saturating_sub(1);
    let max_sy = max_y as f32;
    let src_h_f = src_h as f32;
    let nh_f = spec.nh as f32;

    for dy in 0..spec.nh {
        let sy = ((dy as f32 + 0.5) * src_h_f / nh_f - 0.5).clamp(0.0, max_sy);
        let sy0 = sy.floor() as usize;
        let sy1 = (sy0 + 1).min(max_y);
        let wy1 = sy - sy0 as f32;
        let wy0 = 1.0 - wy1;
        let row_base = (spec.y0 + dy) * dst_w + spec.x0;
        for (dx, xt) in x_taps.iter().enumerate() {
            let p00 = sample_rgb(xt.i0, sy0);
            let p10 = sample_rgb(xt.i1, sy0);
            let p01 = sample_rgb(xt.i0, sy1);
            let p11 = sample_rgb(xt.i1, sy1);
            let out_idx = row_base + dx;
            let wx0 = xt.w0;
            let wx1 = xt.w1;
            for ch in 0..3 {
                let top = p00[ch] as f32 * wx0 + p10[ch] as f32 * wx1;
                let bot = p01[ch] as f32 * wx0 + p11[ch] as f32 * wx1;
                buf[ch * plane + out_idx] = (top * wy0 + bot * wy1) * (1.0 / 255.0);
            }
            buf[3 * plane + out_idx] = 1.0;
        }
    }
    (buf, spec)
}

/// Aspect-preserving bilinear letterbox into a `[4, dst_h, dst_w]` CHW buffer
/// (`R = G = B in [0, 1]` + `valid_mask in {0, 1}`) from a grayscale pixel sampler.
/// Computes single-channel bilinear interpolation once per pixel and writes identical
/// values to all 3 RGB planes, matching [`letterbox_4ch`] with `[v, v, v]` bit-for-bit.
pub fn letterbox_4ch_gray(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    mut sample_gray: impl FnMut(usize, usize) -> u8,
) -> (Vec<f32>, LetterboxSpec) {
    let spec = compute_letterbox_spec(src_w, src_h, dst_w, dst_h);
    let plane = dst_h * dst_w;
    let mut buf = vec![0.0f32; 4 * plane];
    let x_taps = build_resize_taps(src_w, spec.nw);
    let max_y = src_h.saturating_sub(1);
    let max_sy = max_y as f32;
    let src_h_f = src_h as f32;
    let nh_f = spec.nh as f32;

    for dy in 0..spec.nh {
        let sy = ((dy as f32 + 0.5) * src_h_f / nh_f - 0.5).clamp(0.0, max_sy);
        let sy0 = sy.floor() as usize;
        let sy1 = (sy0 + 1).min(max_y);
        let wy1 = sy - sy0 as f32;
        let wy0 = 1.0 - wy1;
        let row_base = (spec.y0 + dy) * dst_w + spec.x0;
        for (dx, xt) in x_taps.iter().enumerate() {
            let p00 = sample_gray(xt.i0, sy0) as f32;
            let p10 = sample_gray(xt.i1, sy0) as f32;
            let p01 = sample_gray(xt.i0, sy1) as f32;
            let p11 = sample_gray(xt.i1, sy1) as f32;
            let top = p00 * xt.w0 + p10 * xt.w1;
            let bot = p01 * xt.w0 + p11 * xt.w1;
            let val = (top * wy0 + bot * wy1) * (1.0 / 255.0);
            let out_idx = row_base + dx;
            buf[out_idx] = val;
            buf[plane + out_idx] = val;
            buf[2 * plane + out_idx] = val;
            buf[3 * plane + out_idx] = 1.0;
        }
    }
    (buf, spec)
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
    let x_taps = build_resize_taps(src_w, dst_w);
    let max_y = src_h.saturating_sub(1);
    let max_sy = max_y as f32;
    let src_h_f = src_h as f32;
    let dst_h_f = dst_h as f32;
    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * src_h_f / dst_h_f - 0.5).clamp(0.0, max_sy);
        let sy0 = sy.floor() as usize;
        let sy1 = (sy0 + 1).min(max_y);
        let wy1 = sy - sy0 as f32;
        let wy0 = 1.0 - wy1;
        let row_base = dy * dst_w;
        for (dx, xt) in x_taps.iter().enumerate() {
            let p00 = sample_rgb(xt.i0, sy0);
            let p10 = sample_rgb(xt.i1, sy0);
            let p01 = sample_rgb(xt.i0, sy1);
            let p11 = sample_rgb(xt.i1, sy1);
            let out_idx = row_base + dx;
            let wx0 = xt.w0;
            let wx1 = xt.w1;
            for ch in 0..3 {
                let top = p00[ch] as f32 * wx0 + p10[ch] as f32 * wx1;
                let bot = p01[ch] as f32 * wx0 + p11[ch] as f32 * wx1;
                buf[ch * plane + out_idx] = (top * wy0 + bot * wy1) * (1.0 / 255.0);
            }
        }
    }
    buf
}

#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
pub(crate) fn verify_simd_oracle() -> Result<(), (usize, usize)> {
    fn check_f32_bits(
        case_id: usize,
        actual: &[f32],
        expected: &[f32],
    ) -> Result<(), (usize, usize)> {
        if actual.len() != expected.len() {
            return Err((case_id, 0));
        }
        if let Some(index) = actual
            .iter()
            .zip(expected)
            .position(|(a, b)| a.to_bits() != b.to_bits())
        {
            return Err((case_id, index));
        }
        Ok(())
    }

    fn scalar_relu(v: f32) -> f32 {
        if v <= 0.0 {
            0.0
        } else {
            v
        }
    }

    fn scalar_add_3tap_row(o_row: &mut [f32], in_row: &[f32], w0: f32, w1: f32, w2: f32) {
        let w = o_row.len();
        if w == 0 {
            return;
        }
        if w == 1 {
            o_row[0] += w1 * in_row[0];
            return;
        }
        o_row[0] += w1 * in_row[0] + w2 * in_row[1];
        for x in 1..w - 1 {
            o_row[x] += w0 * in_row[x - 1] + w1 * in_row[x] + w2 * in_row[x + 1];
        }
        o_row[w - 1] += w0 * in_row[w - 2] + w1 * in_row[w - 1];
    }

    fn reference_dw_conv2d_3x3_s1_relu(
        input: &[f32],
        h: usize,
        w: usize,
        p: &ConvParams,
    ) -> Vec<f32> {
        let plane = h * w;
        let mut out = vec![0.0f32; p.c_out * plane];
        for c in 0..p.c_out {
            let in_c = &input[c * plane..(c + 1) * plane];
            let o_slice = &mut out[c * plane..(c + 1) * plane];
            let wb = c * 9;
            for y in 0..h {
                let o_row = &mut o_slice[y * w..(y + 1) * w];
                o_row.fill(p.b[c]);
                if y > 0 {
                    scalar_add_3tap_row(
                        o_row,
                        &in_c[(y - 1) * w..y * w],
                        p.w[wb],
                        p.w[wb + 1],
                        p.w[wb + 2],
                    );
                }
                scalar_add_3tap_row(
                    o_row,
                    &in_c[y * w..(y + 1) * w],
                    p.w[wb + 3],
                    p.w[wb + 4],
                    p.w[wb + 5],
                );
                if y + 1 < h {
                    scalar_add_3tap_row(
                        o_row,
                        &in_c[(y + 1) * w..(y + 2) * w],
                        p.w[wb + 6],
                        p.w[wb + 7],
                        p.w[wb + 8],
                    );
                }
                for v in o_row {
                    *v = scalar_relu(*v);
                }
            }
        }
        out
    }

    fn reference_conv2d_1x1(
        input: &[f32],
        h: usize,
        w: usize,
        p: &ConvParams,
        relu: bool,
    ) -> Vec<f32> {
        let plane = h * w;
        let mut out = vec![0.0f32; p.c_out * plane];
        for oc in 0..p.c_out {
            let o_slice = &mut out[oc * plane..(oc + 1) * plane];
            o_slice.fill(p.b[oc]);
            for ic in 0..p.c_in {
                let weight = p.w[oc * p.c_in + ic];
                let in_c = &input[ic * plane..(ic + 1) * plane];
                for (dst, &src) in o_slice.iter_mut().zip(in_c.iter()) {
                    *dst += weight * src;
                }
            }
            if relu {
                for v in o_slice {
                    *v = scalar_relu(*v);
                }
            }
        }
        out
    }

    fn reference_conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
        let plane = h * w;
        if h == 0 || w == 0 || p.c_out == 0 {
            return vec![0.0f32; p.c_out * plane];
        }
        let mut out = vec![0.0f32; p.c_out * plane];
        if w < 8 {
            for oc in 0..p.c_out {
                let o_slice = &mut out[oc * plane..(oc + 1) * plane];
                for y in 0..h {
                    let o_row = &mut o_slice[y * w..(y + 1) * w];
                    o_row.fill(p.b[oc]);
                    for ic in 0..p.c_in {
                        let in_c = &input[ic * plane..(ic + 1) * plane];
                        let wb = (oc * p.c_in + ic) * 9;
                        if y > 0 {
                            scalar_add_3tap_row(
                                o_row,
                                &in_c[(y - 1) * w..y * w],
                                p.w[wb],
                                p.w[wb + 1],
                                p.w[wb + 2],
                            );
                        }
                        scalar_add_3tap_row(
                            o_row,
                            &in_c[y * w..(y + 1) * w],
                            p.w[wb + 3],
                            p.w[wb + 4],
                            p.w[wb + 5],
                        );
                        if y + 1 < h {
                            scalar_add_3tap_row(
                                o_row,
                                &in_c[(y + 1) * w..(y + 2) * w],
                                p.w[wb + 6],
                                p.w[wb + 7],
                                p.w[wb + 8],
                            );
                        }
                    }
                    for v in o_row {
                        *v = scalar_relu(*v);
                    }
                }
            }
            return out;
        }
        for oc in 0..p.c_out {
            for y in 0..h {
                for x in 0..w {
                    let mut acc = p.b[oc];
                    for ic in 0..p.c_in {
                        let in_c = &input[ic * plane..(ic + 1) * plane];
                        let wb = (oc * p.c_in + ic) * 9;
                        for ky in 0..3isize {
                            let iy = y as isize + ky - 1;
                            for kx in 0..3isize {
                                let ix = x as isize + kx - 1;
                                let sample =
                                    if iy >= 0 && iy < h as isize && ix >= 0 && ix < w as isize {
                                        in_c[iy as usize * w + ix as usize]
                                    } else {
                                        0.0
                                    };
                                let weight = p.w[wb + ky as usize * 3 + kx as usize];
                                acc += weight * sample;
                            }
                        }
                    }
                    out[oc * plane + y * w + x] = scalar_relu(acc);
                }
            }
        }
        out
    }

    fn reference_conv2d_3x3_s2_relu(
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
        let mut out = vec![0.0f32; p.c_out * out_plane];
        if ow < 8 {
            for oc in 0..p.c_out {
                let o_slice = &mut out[oc * out_plane..(oc + 1) * out_plane];
                o_slice.fill(p.b[oc]);
                for ic in 0..c_in {
                    let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
                    let wb = (oc * c_in + ic) * 9;
                    for oy in 0..oh {
                        let iy_c = (oy * 2) as isize;
                        let o_row = &mut o_slice[oy * ow..(oy + 1) * ow];
                        for ky in 0..3isize {
                            let iy = iy_c + ky - 1;
                            if iy < 0 || iy >= h as isize {
                                continue;
                            }
                            let in_row = &in_c[iy as usize * w..(iy as usize + 1) * w];
                            let w0 = p.w[wb + ky as usize * 3];
                            let w1 = p.w[wb + ky as usize * 3 + 1];
                            let w2 = p.w[wb + ky as usize * 3 + 2];
                            o_row[0] += w1 * in_row[0] + if w > 1 { w2 * in_row[1] } else { 0.0 };
                            for (ox, out_px) in o_row
                                .iter_mut()
                                .enumerate()
                                .take(ow.saturating_sub(1))
                                .skip(1)
                            {
                                let ix = ox * 2;
                                *out_px +=
                                    w0 * in_row[ix - 1] + w1 * in_row[ix] + w2 * in_row[ix + 1];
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
                    *v = scalar_relu(*v);
                }
            }
            return out;
        }
        for oc in 0..p.c_out {
            for oy in 0..oh {
                let iy_c = (oy * 2) as isize;
                for ox in 0..ow {
                    let ix_c = (ox * 2) as isize;
                    let mut acc = p.b[oc];
                    for ic in 0..c_in {
                        let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
                        let wb = (oc * c_in + ic) * 9;
                        for ky in 0..3isize {
                            let iy = iy_c + ky - 1;
                            for kx in 0..3isize {
                                let ix = ix_c + kx - 1;
                                let sample =
                                    if iy >= 0 && iy < h as isize && ix >= 0 && ix < w as isize {
                                        in_c[iy as usize * w + ix as usize]
                                    } else {
                                        0.0
                                    };
                                let weight = p.w[wb + ky as usize * 3 + kx as usize];
                                acc += weight * sample;
                            }
                        }
                    }
                    out[oc * out_plane + oy * ow + ox] = scalar_relu(acc);
                }
            }
        }
        out
    }

    const HALF_ULP: f32 = f32::from_bits(0x3380_0000); // 2^-24
    const ADVERSARIAL_ROW: [f32; 6] = [1.0, HALF_ULP, HALF_ULP, 0.0, 0.0, 0.0];

    let mut case_id = 0usize;

    // Case 1: adversarial ULP non-associativity on `dw_conv2d_3x3_s1_relu`.
    // Tests both `bias + ((w0*l + w1*m) + w2*r)` with `[1.0, 2^-24, 2^-24, 0, 0, 0]`
    // (where `(1.0 + 2^-24) + 2^-24 == 1.0` vs `1.0 + (2^-24 + 2^-24) == 1.0 + 2^-23`)
    // and `bias = 1.0` with `[0.0, 2^-24, 2^-24, 0, 0, 0]` (where `1.0 + ((2^-24 + 2^-24) + 0) == 1.0 + 2^-23`
    // vs `((1.0 + 2^-24) + 2^-24) == 1.0`) across SIMD lanes and vector tails.
    {
        let p_zero_bias = ConvParams {
            w: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0],
            b: vec![0.0],
            c_out: 1,
            c_in: 1,
            k: 3,
        };
        let p_one_bias = ConvParams {
            w: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0],
            b: vec![1.0],
            c_out: 1,
            c_in: 1,
            k: 3,
        };

        case_id += 1;
        let actual_row6 = dw_conv2d_3x3_s1_relu(&ADVERSARIAL_ROW, 1, 6, &p_zero_bias);
        let expected_row6 = reference_dw_conv2d_3x3_s1_relu(&ADVERSARIAL_ROW, 1, 6, &p_zero_bias);
        // At x = 1: `0.0 + ((1.0 + 2^-24) + 2^-24) == 1.0` (left-associative 3-tap sum).
        if actual_row6[1].to_bits() != 1.0f32.to_bits() {
            return Err((case_id, 1));
        }
        check_f32_bits(case_id, &actual_row6, &expected_row6)?;

        for width in [6usize, 7, 10, 11] {
            for shift in 0..4usize {
                case_id += 1;
                let mut row = vec![0.0f32; width];
                for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
                    if shift + i < width {
                        row[shift + i] = v;
                    }
                }
                let actual = dw_conv2d_3x3_s1_relu(&row, 1, width, &p_zero_bias);
                let expected = reference_dw_conv2d_3x3_s1_relu(&row, 1, width, &p_zero_bias);
                check_f32_bits(case_id, &actual, &expected)?;

                case_id += 1;
                let mut row_bias = vec![0.0f32; width];
                if shift + 1 < width {
                    row_bias[shift] = HALF_ULP;
                    row_bias[shift + 1] = HALF_ULP;
                }
                let actual_b = dw_conv2d_3x3_s1_relu(&row_bias, 1, width, &p_one_bias);
                let expected_b = reference_dw_conv2d_3x3_s1_relu(&row_bias, 1, width, &p_one_bias);
                // At interior pixel `shift + 1` (when `shift + 2 < width`):
                // `1.0 + ((2^-24 + 2^-24) + 0.0) == 1.0 + 2^-23` (1 ULP above 1.0).
                if shift + 2 < width && actual_b[shift + 1].to_bits() != 1.0f32.to_bits() + 1 {
                    return Err((case_id, shift + 1));
                }
                check_f32_bits(case_id, &actual_b, &expected_b)?;
            }
        }
    }

    // Deterministic pattern generator with adversarial ULP values, mixed signs, and -0.0.
    let pattern = |idx: usize| -> f32 {
        match idx % 13 {
            0 => 1.0,
            1 => HALF_ULP,
            2 => HALF_ULP,
            3 => 0.0,
            4 => -0.0,
            5 => -1.0,
            6 => -HALF_ULP,
            7 => 0.375,
            8 => -0.625,
            9 => 1.0 + HALF_ULP * 2.0,
            10 => -0.125,
            11 => 2.25,
            _ => -3.5,
        }
    };

    // Case 2: `dw_conv2d_3x3_s1_relu` across boundary widths, SIMD chunks, tails, and mixed signs.
    for &(h, w) in &[(1, 1), (2, 2), (3, 5), (4, 6), (5, 7), (4, 11), (3, 13)] {
        case_id += 1;
        let c_out = 3;
        let input: Vec<f32> = (0..c_out * h * w).map(|i| pattern(i + h * 3 + w)).collect();
        let weights: Vec<f32> = (0..c_out * 9).map(|i| pattern(i * 3 + 1)).collect();
        let biases = vec![1.0, -0.0, -0.5];
        let p = ConvParams {
            w: weights,
            b: biases,
            c_out,
            c_in: 1,
            k: 3,
        };
        let actual = dw_conv2d_3x3_s1_relu(&input, h, w, &p);
        let expected = reference_dw_conv2d_3x3_s1_relu(&input, h, w, &p);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 3: `conv2d_1x1` (`conv1x1_4oc_8px`, `add_1x1_4oc`, `relu_slice`) with and without ReLU,
    // 4-oc + remainder, and spatial tails.
    for &(h, w, relu) in &[
        (3, 7, false),
        (3, 7, true),
        (1, 13, true),
        (2, 6, true),
        (1, 3, true),
    ] {
        case_id += 1;
        let c_in = 4;
        let c_out = 5;
        let mut input: Vec<f32> = (0..c_in * h * w).map(|i| pattern(i + w)).collect();
        for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
            if i < input.len() {
                input[i] = v;
            }
        }
        let weights: Vec<f32> = (0..c_out * c_in).map(|i| pattern(i * 5 + 2)).collect();
        let biases = vec![1.0, -0.0, -0.25, 0.0, -1.5];
        let p = ConvParams {
            w: weights,
            b: biases,
            c_out,
            c_in,
            k: 1,
        };
        let actual = conv2d_1x1(&input, h, w, &p, relu);
        let expected = reference_conv2d_1x1(&input, h, w, &p, relu);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 4: `conv2d_3x3_s1_relu` (direct `< 8` path using `add_3tap_row_1oc`,
    // `8..16` path using `gemm_4x8`, and `>= 16` path using `gemm_4x16`).
    for &(h, w) in &[(3, 6), (4, 7), (4, 8), (5, 11), (3, 13), (3, 19)] {
        case_id += 1;
        let c_in = 2;
        let c_out = 5;
        let mut input: Vec<f32> = (0..c_in * h * w).map(|i| pattern(i + w * 2)).collect();
        for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
            if i < input.len() {
                input[i] = v;
            }
        }
        let weights: Vec<f32> = (0..c_out * c_in * 9).map(|i| pattern(i * 7 + 1)).collect();
        let biases = vec![1.0, -0.0, -0.75, 0.125, -2.0];
        let p = ConvParams {
            w: weights,
            b: biases,
            c_out,
            c_in,
            k: 3,
        };
        let actual = conv2d_3x3_s1_relu(&input, h, w, &p);
        let expected = reference_conv2d_3x3_s1_relu(&input, h, w, &p);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 5: `conv2d_3x3_s2_relu` (`ow < 8` scalar + `relu_slice`, `8..16` `gemm_4x8`,
    // and `ow >= 16` `gemm_4x16` paths).
    for &(h, w) in &[(6, 10), (6, 16), (6, 22), (6, 36)] {
        case_id += 1;
        let c_in = 2;
        let c_out = 5;
        let mut input: Vec<f32> = (0..c_in * h * w).map(|i| pattern(i + h)).collect();
        for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
            if i < input.len() {
                input[i] = v;
            }
        }
        let weights: Vec<f32> = (0..c_out * c_in * 9).map(|i| pattern(i * 5 + 3)).collect();
        let biases = vec![1.0, -0.0, -0.5, 0.25, -1.0];
        let p = ConvParams {
            w: weights,
            b: biases,
            c_out,
            c_in,
            k: 3,
        };
        let actual = conv2d_3x3_s2_relu(&input, c_in, h, w, &p);
        let expected = reference_conv2d_3x3_s2_relu(&input, c_in, h, w, &p);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 6: Signed-zero canonicalization (`-0.0` -> `+0.0`) across SIMD lanes and scalar tail.
    case_id += 1;
    let mut neg_zero = [-0.0f32; 5];
    relu_slice(&mut neg_zero);
    check_f32_bits(case_id, &neg_zero, &[0.0f32; 5])?;

    case_id += 1;
    let neg_zero_dw = dw_conv2d_3x3_s1_relu(
        &[-0.0f32; 5],
        1,
        5,
        &ConvParams {
            w: vec![0.0; 9],
            b: vec![-0.0],
            c_out: 1,
            c_in: 1,
            k: 3,
        },
    );
    check_f32_bits(case_id, &neg_zero_dw, &[0.0f32; 5])?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deterministic_vec(len: usize, seed: u64) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let bits = ((state >> 33) as u32) as f32 / (u32::MAX as f32);
                bits * 2.0 - 1.0
            })
            .collect()
    }

    fn naive_conv2d_3x3_relu(
        input: &[f32],
        c_in: usize,
        h: usize,
        w: usize,
        p: &ConvParams,
        stride: usize,
    ) -> Vec<f32> {
        let oh = if stride == 2 { h / 2 } else { h };
        let ow = if stride == 2 { w / 2 } else { w };
        let in_plane = h * w;
        let out_plane = oh * ow;
        let mut out = vec![0.0f32; p.c_out * out_plane];
        for oc in 0..p.c_out {
            for oy in 0..oh {
                for ox in 0..ow {
                    let mut acc = p.b[oc];
                    for ic in 0..c_in {
                        for ky in 0..3isize {
                            let iy = (oy * stride) as isize + ky - 1;
                            if iy < 0 || iy >= h as isize {
                                continue;
                            }
                            for kx in 0..3isize {
                                let ix = (ox * stride) as isize + kx - 1;
                                if ix < 0 || ix >= w as isize {
                                    continue;
                                }
                                let w_idx = ((oc * c_in + ic) * 3 + ky as usize) * 3 + kx as usize;
                                let in_idx = ic * in_plane + iy as usize * w + ix as usize;
                                acc += p.w[w_idx] * input[in_idx];
                            }
                        }
                    }
                    out[oc * out_plane + oy * ow + ox] = acc.max(0.0);
                }
            }
        }
        out
    }

    #[test]
    fn conv2d_3x3_s1_relu_matches_naive_reference() {
        let cases = [
            (1, 3, 5, 5),
            (3, 5, 7, 8),
            (4, 8, 9, 13),
            (6, 11, 16, 16),
            (8, 15, 11, 19),
            (12, 16, 17, 24),
        ];
        for (idx, &(c_in, c_out, h, w)) in cases.iter().enumerate() {
            let input = deterministic_vec(c_in * h * w, 0x100 + idx as u64);
            let params = ConvParams {
                w: deterministic_vec(c_out * c_in * 9, 0x200 + idx as u64),
                b: deterministic_vec(c_out, 0x300 + idx as u64),
                c_out,
                c_in,
                k: 3,
            };
            let actual = conv2d_3x3_s1_relu(&input, h, w, &params);
            let expected = naive_conv2d_3x3_relu(&input, c_in, h, w, &params, 1);
            assert_eq!(actual.len(), expected.len());
            let max_diff = actual
                .iter()
                .zip(expected.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(
                max_diff <= 1e-6,
                "s1 case ({c_in},{c_out},{h},{w}) max_diff={max_diff}"
            );
        }
    }

    #[test]
    fn conv2d_3x3_s2_relu_matches_naive_reference() {
        let cases = [
            (1, 3, 6, 6),
            (3, 5, 10, 16),
            (4, 8, 17, 19),
            (6, 11, 18, 23),
            (8, 15, 24, 32),
            (12, 16, 25, 33),
        ];
        for (idx, &(c_in, c_out, h, w)) in cases.iter().enumerate() {
            let input = deterministic_vec(c_in * h * w, 0x400 + idx as u64);
            let params = ConvParams {
                w: deterministic_vec(c_out * c_in * 9, 0x500 + idx as u64),
                b: deterministic_vec(c_out, 0x600 + idx as u64),
                c_out,
                c_in,
                k: 3,
            };
            let actual = conv2d_3x3_s2_relu(&input, c_in, h, w, &params);
            let expected = naive_conv2d_3x3_relu(&input, c_in, h, w, &params, 2);
            assert_eq!(actual.len(), expected.len());
            let max_diff = actual
                .iter()
                .zip(expected.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(
                max_diff <= 1e-6,
                "s2 case ({c_in},{c_out},{h},{w}) max_diff={max_diff}"
            );
        }
    }

    fn hash_f32_bits(slice: &[f32]) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &v in slice {
            h ^= v.to_bits() as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    fn assert_f32_bits_eq(got: &[f32], want: &[f32], label: &str) {
        assert_eq!(got.len(), want.len(), "{label}: length mismatch");
        for (idx, (&g, &w)) in got.iter().zip(want.iter()).enumerate() {
            assert_eq!(
                g.to_bits(),
                w.to_bits(),
                "{label}: bit mismatch at index {idx}: got={g} ({:#010x}) want={w} ({:#010x})",
                g.to_bits(),
                w.to_bits()
            );
        }
    }

    fn det_f32_vec(len: usize, seed: u32) -> Vec<f32> {
        let mut s = seed.wrapping_add(0x9e37_79b9);
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                ((s as i32) as f32) * (1.0 / (i32::MAX as f32)) * 1.75
            })
            .collect()
    }

    fn ref_conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
        let plane = h * w;
        let k_len = p.c_in * 9;
        let mut out = vec![0.0f32; p.c_out * plane];
        for oc in 0..p.c_out {
            let w_oc = &p.w[oc * k_len..(oc + 1) * k_len];
            for y in 0..h {
                for x in 0..w {
                    let mut acc = p.b[oc];
                    for ic in 0..p.c_in {
                        let in_c = &input[ic * plane..(ic + 1) * plane];
                        let base_k = ic * 9;
                        for ky in 0..3isize {
                            let iy = y as isize + ky - 1;
                            for kx in 0..3isize {
                                let ix = x as isize + kx - 1;
                                let xv = if iy >= 0 && iy < h as isize && ix >= 0 && ix < w as isize
                                {
                                    in_c[iy as usize * w + ix as usize]
                                } else {
                                    0.0
                                };
                                let wk = w_oc[base_k + ky as usize * 3 + kx as usize];
                                acc += wk * xv;
                            }
                        }
                    }
                    if acc <= 0.0 {
                        acc = 0.0;
                    }
                    out[oc * plane + y * w + x] = acc;
                }
            }
        }
        out
    }

    fn ref_conv2d_3x3_s2_relu(
        input: &[f32],
        c_in: usize,
        h: usize,
        w: usize,
        p: &ConvParams,
    ) -> Vec<f32> {
        let oh = h / 2;
        let ow = w / 2;
        let in_plane = h * w;
        let out_plane = oh * ow;
        let k_len = c_in * 9;
        let mut out = vec![0.0f32; p.c_out * out_plane];
        for oc in 0..p.c_out {
            let w_oc = &p.w[oc * k_len..(oc + 1) * k_len];
            for oy in 0..oh {
                let iy_c = (oy * 2) as isize;
                for ox in 0..ow {
                    let ix_c = (ox * 2) as isize;
                    let mut acc = p.b[oc];
                    for ic in 0..c_in {
                        let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
                        let base_k = ic * 9;
                        for ky in 0..3isize {
                            let iy = iy_c + ky - 1;
                            for kx in 0..3isize {
                                let ix = ix_c + kx - 1;
                                let xv = if iy >= 0 && iy < h as isize && ix >= 0 && ix < w as isize
                                {
                                    in_c[iy as usize * w + ix as usize]
                                } else {
                                    0.0
                                };
                                let wk = w_oc[base_k + ky as usize * 3 + kx as usize];
                                acc += wk * xv;
                            }
                        }
                    }
                    if acc <= 0.0 {
                        acc = 0.0;
                    }
                    out[oc * out_plane + oy * ow + ox] = acc;
                }
            }
        }
        out
    }

    fn ref_conv2d_1x1(input: &[f32], h: usize, w: usize, p: &ConvParams, relu: bool) -> Vec<f32> {
        let plane = h * w;
        let mut out = vec![0.0f32; p.c_out * plane];
        for oc in 0..p.c_out {
            let w_row = &p.w[oc * p.c_in..(oc + 1) * p.c_in];
            let o_slice = &mut out[oc * plane..(oc + 1) * plane];
            o_slice.fill(p.b[oc]);
            for (ic, &weight) in w_row.iter().enumerate() {
                let in_c = &input[ic * plane..(ic + 1) * plane];
                for (dst, &src) in o_slice.iter_mut().zip(in_c.iter()) {
                    *dst += weight * src;
                }
            }
            if relu {
                for v in o_slice {
                    if *v <= 0.0 {
                        *v = 0.0;
                    }
                }
            }
        }
        out
    }

    fn ref_upsample_bilinear_2x(input: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
        let oh = h * 2;
        let ow = w * 2;
        let in_plane = h * w;
        let out_plane = oh * ow;
        let mut out = vec![0.0f32; c * out_plane];
        for ch in 0..c {
            let src = &input[ch * in_plane..(ch + 1) * in_plane];
            let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
            for oy in 0..oh {
                let sy = ((oy as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (h - 1) as f32);
                let y0 = sy.floor() as usize;
                let y1 = (y0 + 1).min(h - 1);
                let wy1 = sy - y0 as f32;
                let wy0 = 1.0 - wy1;
                for ox in 0..ow {
                    let sx = ((ox as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (w - 1) as f32);
                    let x0 = sx.floor() as usize;
                    let x1 = (x0 + 1).min(w - 1);
                    let wx1 = sx - x0 as f32;
                    let wx0 = 1.0 - wx1;
                    let top = src[y0 * w + x0] * wx0 + src[y0 * w + x1] * wx1;
                    let bot = src[y1 * w + x0] * wx0 + src[y1 * w + x1] * wx1;
                    dst[oy * ow + ox] = top * wy0 + bot * wy1;
                }
            }
        }
        out
    }

    fn ref_letterbox_4ch(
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

    fn ref_resize_rgb_3ch(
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

    #[test]
    fn conv2d_3x3_s1_relu_matches_scalar_reference_to_bits() {
        let single_pool = scan_primitives::parallel::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("single-thread pool");
        for (idx, &(c_in, c_out, h, w)) in [
            (3, 5, 4, 8),
            (4, 9, 5, 9),
            (5, 7, 4, 15),
            (6, 8, 5, 16),
            (4, 11, 5, 17),
            (7, 12, 6, 24),
            (3, 9, 4, 25),
            (4, 8, 4, 48),
        ]
        .iter()
        .enumerate()
        {
            let seed = (idx as u32 + 1) * 101;
            let input = det_f32_vec(c_in * h * w, seed);
            let p = ConvParams {
                w: det_f32_vec(c_out * c_in * 9, seed + 1),
                b: det_f32_vec(c_out, seed + 2),
                c_out,
                c_in,
                k: 3,
            };
            let want = ref_conv2d_3x3_s1_relu(&input, h, w, &p);
            let got_par = conv2d_3x3_s1_relu(&input, h, w, &p);
            let got_st = single_pool.install(|| conv2d_3x3_s1_relu(&input, h, w, &p));
            assert_f32_bits_eq(
                &got_par,
                &want,
                &format!("s1 par ({c_in}->{c_out} {h}x{w})"),
            );
            assert_f32_bits_eq(
                &got_st,
                &want,
                &format!("s1 single ({c_in}->{c_out} {h}x{w})"),
            );
        }
    }

    #[test]
    fn conv2d_3x3_s2_relu_matches_scalar_reference_to_bits() {
        let single_pool = scan_primitives::parallel::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("single-thread pool");
        for (idx, &(c_in, c_out, h, w)) in [
            (4, 5, 8, 16),
            (3, 9, 10, 18),
            (4, 7, 9, 19),
            (5, 11, 8, 30),
            (4, 8, 10, 32),
            (6, 9, 11, 35),
            (4, 12, 12, 48),
            (3, 8, 8, 64),
        ]
        .iter()
        .enumerate()
        {
            let seed = (idx as u32 + 1) * 211;
            let input = det_f32_vec(c_in * h * w, seed);
            let p = ConvParams {
                w: det_f32_vec(c_out * c_in * 9, seed + 1),
                b: det_f32_vec(c_out, seed + 2),
                c_out,
                c_in,
                k: 3,
            };
            let want = ref_conv2d_3x3_s2_relu(&input, c_in, h, w, &p);
            let got_par = conv2d_3x3_s2_relu(&input, c_in, h, w, &p);
            let got_st = single_pool.install(|| conv2d_3x3_s2_relu(&input, c_in, h, w, &p));
            assert_f32_bits_eq(
                &got_par,
                &want,
                &format!("s2 par ({c_in}->{c_out} {h}x{w})"),
            );
            assert_f32_bits_eq(
                &got_st,
                &want,
                &format!("s2 single ({c_in}->{c_out} {h}x{w})"),
            );
        }
    }

    #[test]
    fn conv2d_1x1_matches_scalar_reference_to_bits() {
        for (idx, &(c_in, c_out, h, w)) in [
            (5, 1, 1, 1),
            (7, 2, 1, 3),
            (6, 4, 1, 7),
            (8, 9, 1, 8),
            (11, 9, 3, 5),
            (12, 7, 2, 8),
            (16, 12, 3, 7),
            (28, 9, 12, 16),
            (14, 8, 17, 31),
        ]
        .iter()
        .enumerate()
        {
            let seed = (idx as u32 + 1) * 307;
            let input = det_f32_vec(c_in * h * w, seed);
            let p = ConvParams {
                w: det_f32_vec(c_out * c_in, seed + 1),
                b: det_f32_vec(c_out, seed + 2),
                c_out,
                c_in,
                k: 1,
            };
            for relu in [false, true] {
                let want = ref_conv2d_1x1(&input, h, w, &p, relu);
                let got = conv2d_1x1(&input, h, w, &p, relu);
                assert_f32_bits_eq(
                    &got,
                    &want,
                    &format!("1x1 ({c_in}->{c_out} {h}x{w} relu={relu})"),
                );
            }
        }

        // Verify signed-zero (-0.0) behavior: -0.0 input * +0.0 weight = -0.0, so the
        // accumulator reaches ReLU as -0.0 (preserving -0.0 when relu=false and
        // canonicalizing to +0.0 when relu=true across both SIMD128 and scalar/tail paths).
        let p_neg_zero = ConvParams {
            w: vec![0.0; 9 * 4],
            b: vec![-0.0; 9],
            c_out: 9,
            c_in: 4,
            k: 1,
        };
        let neg_zeros = vec![-0.0f32; 4 * 13];
        for relu in [false, true] {
            let want = ref_conv2d_1x1(&neg_zeros, 1, 13, &p_neg_zero, relu);
            let got = conv2d_1x1(&neg_zeros, 1, 13, &p_neg_zero, relu);
            assert_f32_bits_eq(&got, &want, &format!("1x1 signed-zero relu={relu}"));
            for oc in 0..9 {
                for x in 0..13 {
                    let v = got[oc * 13 + x];
                    let expected_bits = if relu {
                        0.0f32.to_bits()
                    } else {
                        (-0.0f32).to_bits()
                    };
                    assert_eq!(
                        v.to_bits(),
                        expected_bits,
                        "1x1 signed-zero oc={oc} x={x} relu={relu}"
                    );
                }
            }
        }
    }

    #[test]
    fn upsample_and_dec_stage_match_reference_to_bits() {
        let low_h = 6usize;
        let low_w = 8usize;
        let c_low = 12usize;
        let c_up = 8usize;
        let c_skip = 8usize;
        let low = det_f32_vec(c_low * low_h * low_w, 401);
        let skip = det_f32_vec(c_skip * (low_h * 2) * (low_w * 2), 402);

        let up_ref = ref_upsample_bilinear_2x(&low, c_low, low_h, low_w);
        let up_got = upsample_bilinear_2x(&low, c_low, low_h, low_w);
        assert_f32_bits_eq(&up_got, &up_ref, "upsample_bilinear_2x");

        let mut up_into = vec![-123.0f32; up_ref.len() + 17];
        upsample_bilinear_2x_into(&low, c_low, low_h, low_w, &mut up_into[..up_ref.len()]);
        assert_f32_bits_eq(
            &up_into[..up_ref.len()],
            &up_ref,
            "upsample_bilinear_2x_into",
        );

        let stage = DecStageParams {
            up: ConvParams {
                w: det_f32_vec(c_up * c_low, 403),
                b: det_f32_vec(c_up, 404),
                c_out: c_up,
                c_in: c_low,
                k: 1,
            },
            conv: ConvParams {
                w: det_f32_vec(c_up * (c_up + c_skip) * 9, 405),
                b: det_f32_vec(c_up, 406),
                c_out: c_up,
                c_in: c_up + c_skip,
                k: 3,
            },
            ds: DsBlockParams {
                dw: ConvParams {
                    w: det_f32_vec(c_up * 9, 407),
                    b: det_f32_vec(c_up, 408),
                    c_out: c_up,
                    c_in: 1,
                    k: 3,
                },
                pw: ConvParams {
                    w: det_f32_vec(c_up * c_up, 409),
                    b: det_f32_vec(c_up, 410),
                    c_out: c_up,
                    c_in: c_up,
                    k: 1,
                },
                use_res: true,
            },
        };

        let proj_ref = ref_conv2d_1x1(&low, low_h, low_w, &stage.up, false);
        let up_stage_ref = ref_upsample_bilinear_2x(&proj_ref, stage.up.c_out, low_h, low_w);
        let mut cat_ref = Vec::with_capacity(up_stage_ref.len() + skip.len());
        cat_ref.extend_from_slice(&up_stage_ref);
        cat_ref.extend_from_slice(&skip);
        let fused_ref = ref_conv2d_3x3_s1_relu(&cat_ref, low_h * 2, low_w * 2, &stage.conv);
        let expected = ds_block(&fused_ref, low_h * 2, low_w * 2, &stage.ds);

        let actual = dec_stage(&low, &skip, low_h, low_w, &stage);
        assert_f32_bits_eq(&actual, &expected, "dec_stage");
    }

    #[test]
    fn letterbox_and_resize_match_reference_and_gray_helper_to_bits() {
        for &(src_w, src_h, dst_w, dst_h) in &[
            (600usize, 800usize, 384usize, 512usize),
            (800, 600, 384, 512),
            (384, 512, 384, 512),
            (1, 1, 384, 512),
            (1, 500, 384, 512),
            (500, 1, 384, 512),
            (37, 53, 64, 48),
        ] {
            let sample_rgb = |x: usize, y: usize| -> [u8; 3] {
                [
                    ((x.wrapping_mul(37) ^ y.wrapping_mul(17)) & 0xff) as u8,
                    ((x.wrapping_mul(13) + y.wrapping_mul(29)) & 0xff) as u8,
                    ((x.wrapping_mul(7) + y.wrapping_mul(53) + 11) & 0xff) as u8,
                ]
            };
            let (want_buf, want_spec) = ref_letterbox_4ch(src_w, src_h, dst_w, dst_h, sample_rgb);
            let (got_buf, got_spec) = letterbox_4ch(src_w, src_h, dst_w, dst_h, sample_rgb);
            assert_eq!(got_spec, want_spec, "letterbox spec ({src_w}x{src_h})");
            assert_f32_bits_eq(
                &got_buf,
                &want_buf,
                &format!("letterbox_4ch ({src_w}x{src_h})"),
            );

            let sample_gray = |x: usize, y: usize| -> u8 {
                ((x.wrapping_mul(41) ^ y.wrapping_mul(19).wrapping_add(7)) & 0xff) as u8
            };
            let (want_gray_buf, want_gray_spec) =
                ref_letterbox_4ch(src_w, src_h, dst_w, dst_h, |x, y| {
                    let v = sample_gray(x, y);
                    [v, v, v]
                });
            let (got_gray_buf, got_gray_spec) =
                letterbox_4ch_gray(src_w, src_h, dst_w, dst_h, sample_gray);
            assert_eq!(
                got_gray_spec, want_gray_spec,
                "letterbox_gray spec ({src_w}x{src_h})"
            );
            assert_f32_bits_eq(
                &got_gray_buf,
                &want_gray_buf,
                &format!("letterbox_4ch_gray ({src_w}x{src_h})"),
            );
        }

        let resize_sample = |x: usize, y: usize| -> [u8; 3] {
            [
                ((x * 11 + y * 23) & 0xff) as u8,
                (((x * 29) ^ (y * 7)) & 0xff) as u8,
                ((x * 5 + y * 31 + 3) & 0xff) as u8,
            ]
        };
        let want_resize = ref_resize_rgb_3ch(137, 211, 64, 48, resize_sample);
        let got_resize = resize_rgb_3ch(137, 211, 64, 48, resize_sample);
        assert_f32_bits_eq(&got_resize, &want_resize, "resize_rgb_3ch");
    }

    #[test]
    fn full_models_preserve_exact_pre_optimization_to_bits() {
        let layout_model = page_layout::global_page_layout_model();
        let sample_gray = |x: usize, y: usize| -> u8 {
            let dark =
                y > 80 && y < 720 && ((x > 50 && x < 260) || (x > 340 && x < 550)) && (y % 18 < 6);
            if dark {
                40
            } else {
                240
            }
        };
        let sample_rgb = |x: usize, y: usize| -> [u8; 3] {
            let v = sample_gray(x, y);
            [v, v, v]
        };

        let (lb_buf, lb_spec) = letterbox_4ch(
            600,
            800,
            page_layout::LAYOUT_IN_W,
            page_layout::LAYOUT_IN_H,
            sample_rgb,
        );
        assert_eq!(
            lb_spec,
            LetterboxSpec {
                nw: 384,
                nh: 512,
                x0: 0,
                y0: 0
            }
        );
        assert_eq!(hash_f32_bits(&lb_buf), 0x07dfb697ca1f70ed);

        let (masks_par, gutter_par) = layout_model.forward(&lb_buf);
        assert!(
            masks_par
                .iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            "PageLayoutNet masks must be finite probabilities"
        );
        assert!(
            gutter_par
                .iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            "PageLayoutNet gutter must be finite probabilities"
        );

        // Verify single-thread direct-CHW execution produces exact same bits as multi-thread
        // (platform libm expf inside sigmoid can differ by 1 ULP across OSes, so pin exact
        // same-target parity rather than an OS-specific hash of expf outputs).
        let single_pool = scan_primitives::parallel::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("single-thread pool");
        let (masks_st, gutter_st) = single_pool.install(|| layout_model.forward(&lb_buf));
        assert_f32_bits_eq(&masks_st, &masks_par, "PageLayoutNet masks single vs multi");
        assert_f32_bits_eq(
            &gutter_st,
            &gutter_par,
            "PageLayoutNet gutter single vs multi",
        );

        let analysis_rgb = page_layout::analyze_page_layout(600, 800, sample_rgb);
        let analysis_gray = page_layout::analyze_page_layout_gray(600, 800, sample_gray);
        let dbg_rgb = format!("{analysis_rgb:?}");
        let dbg_gray = format!("{analysis_gray:?}");
        assert_eq!(dbg_rgb, dbg_gray, "gray vs rgb PageLayoutAnalysis mismatch");

        let orient_model = orientation::global_orientation_model();
        let o_plane = orientation::ORIENTATION_IN_SZ * orientation::ORIENTATION_IN_SZ;
        let mut o_inp = vec![0.90f32; 3 * o_plane];
        for row in (20..orientation::ORIENTATION_IN_SZ - 20).step_by(14) {
            for r in row..(row + 4).min(orientation::ORIENTATION_IN_SZ) {
                for c in 24..(orientation::ORIENTATION_IN_SZ - 24) {
                    let idx = r * orientation::ORIENTATION_IN_SZ + c;
                    o_inp[idx] = 0.2;
                    o_inp[o_plane + idx] = 0.2;
                    o_inp[2 * o_plane + idx] = 0.2;
                }
            }
        }
        let o_logits = orient_model.forward_logits(&o_inp);
        assert_eq!(
            o_logits.map(f32::to_bits),
            [1067282170, 3227494149, 1079080918, 3227215873, 1035373864]
        );
        let o_logits_st = single_pool.install(|| orient_model.forward_logits(&o_inp));
        assert_eq!(o_logits_st.map(f32::to_bits), o_logits.map(f32::to_bits));

        let table_model = table_grid::global_table_grid_model();
        let t_plane = table_grid::TABLE_IN_SZ * table_grid::TABLE_IN_SZ;
        let mut t_inp = vec![0.92f32; 3 * t_plane];
        for c in 0..3 {
            let base = c * t_plane;
            for &r in &[96usize, 192, 288] {
                for y in (r - 1)..=(r + 1) {
                    for x in 16..(table_grid::TABLE_IN_SZ - 16) {
                        t_inp[base + y * table_grid::TABLE_IN_SZ + x] = 0.15;
                    }
                }
            }
            for &col in &[128usize, 256] {
                for y in 16..(table_grid::TABLE_IN_SZ - 16) {
                    for x in (col - 1)..=(col + 1) {
                        t_inp[base + y * table_grid::TABLE_IN_SZ + x] = 0.15;
                    }
                }
            }
        }
        let (s2, r1, c1) = table_model.forward(&t_inp);
        assert!(s2.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        assert!(r1.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        assert!(c1.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        let (s2_st, r1_st, c1_st) = single_pool.install(|| table_model.forward(&t_inp));
        assert_f32_bits_eq(&s2_st, &s2, "TableGridNet s2 single vs multi");
        assert_f32_bits_eq(&r1_st, &r1, "TableGridNet r1 single vs multi");
        assert_f32_bits_eq(&c1_st, &c1, "TableGridNet c1 single vs multi");
    }

    #[test]
    fn simd_oracle_matches_scalar_reference_bit_for_bit() {
        assert_eq!(verify_simd_oracle(), Ok(()));
    }
}
