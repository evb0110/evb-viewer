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
    /// Pre-packed 4-output-channel interleaved weights `[c_out / 4, k_len, 4]`
    /// so 4-oc GEMM / 1x1 kernels load all 4 channel weights with one `v128_load`.
    pub w_packed_4: Vec<f32>,
    /// Pre-packed 8-output-channel interleaved weights `[c_out / 8, k_len, 8]`
    /// so 8-oc GEMM / 1x1 kernels load 8 channel weights with two contiguous `v128_load`s.
    pub w_packed_8: Vec<f32>,
    /// True when every weight is finite, allowing exact IEEE-754 skipping of
    /// all-zero input tiles (`0.0 * finite == 0.0`) on ReLU-terminated convs.
    pub all_weights_finite: bool,
}

fn pack_conv_weights_4(w: &[f32], c_out: usize) -> Vec<f32> {
    let blocks = c_out / 4;
    if blocks == 0 || c_out == 0 || !w.len().is_multiple_of(c_out) {
        return Vec::new();
    }
    let k_len = w.len() / c_out;
    let mut packed = vec![0.0f32; blocks * k_len * 4];
    for b in 0..blocks {
        let oc0 = b * 4;
        let r0 = &w[oc0 * k_len..(oc0 + 1) * k_len];
        let r1 = &w[(oc0 + 1) * k_len..(oc0 + 2) * k_len];
        let r2 = &w[(oc0 + 2) * k_len..(oc0 + 3) * k_len];
        let r3 = &w[(oc0 + 3) * k_len..(oc0 + 4) * k_len];
        let dst = &mut packed[b * k_len * 4..(b + 1) * k_len * 4];
        for k in 0..k_len {
            let off = k * 4;
            dst[off] = r0[k];
            dst[off + 1] = r1[k];
            dst[off + 2] = r2[k];
            dst[off + 3] = r3[k];
        }
    }
    packed
}

fn pack_conv_weights_8(w: &[f32], c_out: usize) -> Vec<f32> {
    let blocks = c_out / 8;
    if blocks == 0 || c_out == 0 || !w.len().is_multiple_of(c_out) {
        return Vec::new();
    }
    let k_len = w.len() / c_out;
    let mut packed = vec![0.0f32; blocks * k_len * 8];
    for b in 0..blocks {
        let oc0 = b * 8;
        let dst = &mut packed[b * k_len * 8..(b + 1) * k_len * 8];
        for k in 0..k_len {
            let off = k * 8;
            for r in 0..8 {
                dst[off + r] = w[(oc0 + r) * k_len + k];
            }
        }
    }
    packed
}

impl ConvParams {
    pub fn new(w: Vec<f32>, b: Vec<f32>, c_out: usize, c_in: usize, k: usize) -> Self {
        let w_packed_4 = pack_conv_weights_4(&w, c_out);
        let w_packed_8 = pack_conv_weights_8(&w, c_out);
        let all_weights_finite = w.iter().all(|v| v.is_finite());
        Self {
            w,
            b,
            c_out,
            c_in,
            k,
            w_packed_4,
            w_packed_8,
            all_weights_finite,
        }
    }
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
        ConvParams::new(w.data, b.data, c_out, c_in, k)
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

/// Maximum input channels packed per K-block so `col` stays L1D-resident
/// while minimizing intermediate output reloads in deep decoder convs.
const CONV3X3_KC_CHANS: usize = 64;

#[inline(always)]
fn slice_has_nonzero(slice: &[f32]) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_ne, f32x4_splat, v128_any_true, v128_load, v128_or};
        let zero = f32x4_splat(0.0);
        let mut acc = zero;
        let len = slice.len();
        let ptr = slice.as_ptr();
        let mut i = 0usize;
        // SAFETY: `i + 4 <= len` stays within `slice`.
        unsafe {
            while i + 4 <= len {
                let v = v128_load(ptr.add(i) as *const _);
                acc = v128_or(acc, f32x4_ne(v, zero));
                i = i.wrapping_add(4);
            }
        }
        if v128_any_true(acc) {
            return true;
        }
        while i < len {
            if slice[i] != 0.0 {
                return true;
            }
            i = i.wrapping_add(1);
        }
        false
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        slice.iter().any(|&v| v != 0.0)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn pack_3x3_s2_block<const TW: usize>(
    input: &[f32],
    ic_start: usize,
    ic_end: usize,
    h: usize,
    w: usize,
    oy: usize,
    ox_start: usize,
    skip_zeros: bool,
    col: &mut [f32],
    nz_bases: &mut Vec<u32>,
) {
    nz_bases.clear();
    let in_plane = h * w;
    let has_top = oy > 0;
    let has_bot = oy * 2 + 1 < h;
    let ix_start = ox_start * 2;
    let interior_x = ix_start > 0 && ix_start + TW * 2 - 1 < w;
    let win_lo = ix_start.saturating_sub(1);
    let win_hi = (ix_start + TW * 2).min(w);
    let mut dst_off = 0usize;
    let triple = TW * 3;
    for ic in ic_start..ic_end {
        let in_c = &input[ic * in_plane..(ic + 1) * in_plane];
        let base_k = ic * 9;
        if has_top {
            let row = &in_c[(oy * 2 - 1) * w..(oy * 2) * w];
            if !skip_zeros || slice_has_nonzero(&row[win_lo..win_hi]) {
                pack_s2_row::<TW>(
                    row,
                    ix_start,
                    interior_x,
                    &mut col[dst_off..dst_off + triple],
                );
                nz_bases.push(base_k as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        } else if !skip_zeros {
            col[dst_off..dst_off + triple].fill(0.0);
            nz_bases.push(base_k as u32);
            dst_off = dst_off.wrapping_add(triple);
        }
        {
            let row = &in_c[(oy * 2) * w..(oy * 2 + 1) * w];
            if !skip_zeros || slice_has_nonzero(&row[win_lo..win_hi]) {
                pack_s2_row::<TW>(
                    row,
                    ix_start,
                    interior_x,
                    &mut col[dst_off..dst_off + triple],
                );
                nz_bases.push((base_k + 3) as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        }
        if has_bot {
            let row = &in_c[(oy * 2 + 1) * w..(oy * 2 + 2) * w];
            if !skip_zeros || slice_has_nonzero(&row[win_lo..win_hi]) {
                pack_s2_row::<TW>(
                    row,
                    ix_start,
                    interior_x,
                    &mut col[dst_off..dst_off + triple],
                );
                nz_bases.push((base_k + 6) as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        } else if !skip_zeros {
            col[dst_off..dst_off + triple].fill(0.0);
            nz_bases.push((base_k + 6) as u32);
            dst_off = dst_off.wrapping_add(triple);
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

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn pack_3x3_s1_block<const TW: usize>(
    input: &[f32],
    ic_start: usize,
    ic_end: usize,
    h: usize,
    w: usize,
    y: usize,
    x_start: usize,
    skip_zeros: bool,
    col: &mut [f32],
    nz_bases: &mut Vec<u32>,
) {
    nz_bases.clear();
    let plane = h * w;
    let has_top = y > 0;
    let has_bot = y + 1 < h;
    let at_left = x_start == 0;
    let at_right = x_start + TW == w;
    let win_lo = x_start.saturating_sub(1);
    let win_hi = (x_start + TW + 1).min(w);
    let mut dst_off = 0usize;
    let triple = TW * 3;
    for ic in ic_start..ic_end {
        let in_c = &input[ic * plane..(ic + 1) * plane];
        let base_k = ic * 9;
        if has_top {
            let row = &in_c[(y - 1) * w..y * w];
            if !skip_zeros || slice_has_nonzero(&row[win_lo..win_hi]) {
                pack_s1_row::<TW>(
                    row,
                    x_start,
                    at_left,
                    at_right,
                    &mut col[dst_off..dst_off + triple],
                );
                nz_bases.push(base_k as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        } else if !skip_zeros {
            col[dst_off..dst_off + triple].fill(0.0);
            nz_bases.push(base_k as u32);
            dst_off = dst_off.wrapping_add(triple);
        }
        {
            let row = &in_c[y * w..(y + 1) * w];
            if !skip_zeros || slice_has_nonzero(&row[win_lo..win_hi]) {
                pack_s1_row::<TW>(
                    row,
                    x_start,
                    at_left,
                    at_right,
                    &mut col[dst_off..dst_off + triple],
                );
                nz_bases.push((base_k + 3) as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        }
        if has_bot {
            let row = &in_c[(y + 1) * w..(y + 2) * w];
            if !skip_zeros || slice_has_nonzero(&row[win_lo..win_hi]) {
                pack_s1_row::<TW>(
                    row,
                    x_start,
                    at_left,
                    at_right,
                    &mut col[dst_off..dst_off + triple],
                );
                nz_bases.push((base_k + 6) as u32);
                dst_off = dst_off.wrapping_add(triple);
            }
        } else if !skip_zeros {
            col[dst_off..dst_off + triple].fill(0.0);
            nz_bases.push((base_k + 6) as u32);
            dst_off = dst_off.wrapping_add(triple);
        }
    }
}

/// Runs all output channels for ONE L1-resident K-block 16-wide tile (`TW == 16`),
/// accumulating into CHW output with optional bias initialization and final ReLU.
///
/// # Safety
/// Caller guarantees `ox + 16 <= ow`, `row_base + ow <= out_plane`, `out_ptr` has
/// exclusive write access to `oc * out_plane + row_base + ox .. + 16`, and every
/// `k_base` in `nz_bases` satisfies `(k_base as usize) + 3 <= k_len`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn gemm_tile16_to_chw_block(
    p: &ConvParams,
    col: &[f32],
    nz_bases: &[u32],
    k_len: usize,
    ox: usize,
    out_ptr: ChwOutPtr,
    out_plane: usize,
    row_base: usize,
    init_from_bias: bool,
    relu: bool,
) {
    let base = out_ptr.as_ptr().add(row_base + ox);
    let c_out = p.c_out;
    let blocks = c_out / 4;
    let packed_stride = k_len * 4;
    for b in 0..blocks {
        let oc = b * 4;
        let wp = &p.w_packed_4[b * packed_stride..(b + 1) * packed_stride];
        let bias = [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]];
        gemm_4x16_packed_triples(
            wp,
            col,
            nz_bases,
            k_len,
            bias,
            init_from_bias,
            relu,
            std::slice::from_raw_parts_mut(base.add(oc * out_plane), 16),
            std::slice::from_raw_parts_mut(base.add((oc + 1) * out_plane), 16),
            std::slice::from_raw_parts_mut(base.add((oc + 2) * out_plane), 16),
            std::slice::from_raw_parts_mut(base.add((oc + 3) * out_plane), 16),
        );
    }
    for oc in blocks * 4..c_out {
        let wk = &p.w[oc * k_len..(oc + 1) * k_len];
        gemm_1x16_triples(
            wk,
            col,
            nz_bases,
            p.b[oc],
            init_from_bias,
            relu,
            std::slice::from_raw_parts_mut(base.add(oc * out_plane), 16),
        );
    }
}

/// Runs all output channels for ONE L1-resident K-block 8-wide tile (`TW == 8`),
/// accumulating into CHW output with optional bias initialization and final ReLU.
///
/// # Safety
/// Caller guarantees `ox + 8 <= ow`, `row_base + ow <= out_plane`, `out_ptr` has
/// exclusive write access to `oc * out_plane + row_base + ox .. + 8`, and every
/// `k_base` in `nz_bases` satisfies `(k_base as usize) + 3 <= k_len`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn gemm_tile8_to_chw_block(
    p: &ConvParams,
    col: &[f32],
    nz_bases: &[u32],
    k_len: usize,
    ox: usize,
    out_ptr: ChwOutPtr,
    out_plane: usize,
    row_base: usize,
    init_from_bias: bool,
    relu: bool,
) {
    let base = out_ptr.as_ptr().add(row_base + ox);
    let c_out = p.c_out;
    let blocks8 = c_out / 8;
    let packed8_stride = k_len * 8;
    for b in 0..blocks8 {
        let oc = b * 8;
        let wp = &p.w_packed_8[b * packed8_stride..(b + 1) * packed8_stride];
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
        gemm_8x8_packed_triples(
            wp,
            col,
            nz_bases,
            k_len,
            bias,
            init_from_bias,
            relu,
            [
                std::slice::from_raw_parts_mut(base.add(oc * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 1) * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 2) * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 3) * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 4) * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 5) * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 6) * out_plane), 8),
                std::slice::from_raw_parts_mut(base.add((oc + 7) * out_plane), 8),
            ],
        );
    }
    let mut oc = blocks8 * 8;
    if oc + 4 <= c_out {
        let b4 = oc / 4;
        let packed4_stride = k_len * 4;
        let wp = &p.w_packed_4[b4 * packed4_stride..(b4 + 1) * packed4_stride];
        let bias = [p.b[oc], p.b[oc + 1], p.b[oc + 2], p.b[oc + 3]];
        gemm_4x8_packed_triples(
            wp,
            col,
            nz_bases,
            k_len,
            bias,
            init_from_bias,
            relu,
            std::slice::from_raw_parts_mut(base.add(oc * out_plane), 8),
            std::slice::from_raw_parts_mut(base.add((oc + 1) * out_plane), 8),
            std::slice::from_raw_parts_mut(base.add((oc + 2) * out_plane), 8),
            std::slice::from_raw_parts_mut(base.add((oc + 3) * out_plane), 8),
        );
        oc += 4;
    }
    while oc < c_out {
        let wk = &p.w[oc * k_len..(oc + 1) * k_len];
        gemm_1x8_triples(
            wk,
            col,
            nz_bases,
            p.b[oc],
            init_from_bias,
            relu,
            std::slice::from_raw_parts_mut(base.add(oc * out_plane), 8),
        );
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
        assert!(input.len() >= in_len);
        assert!(p.w.len() >= w_len);
        assert!(p.b.len() >= c_out);
        let mut out = vec![0.0f32; out_len];
        let out_ptr = ChwOutPtr(out.as_mut_ptr());
        let num_16 = ow / 16;
        let has_mid_8 = (ow - num_16 * 16) >= 8;
        let has_tail_8 = !ow.is_multiple_of(8);
        let kc_chans = c_in.min(CONV3X3_KC_CHANS);
        let kc_k = kc_chans * 9;
        let tile_len = if num_16 > 0 { kc_k * 16 } else { kc_k * 8 };
        let skip_zeros = p.all_weights_finite;
        (0..oh).into_par_iter().for_each_init(
            || {
                (
                    vec![0.0f32; tile_len],
                    Vec::<u32>::with_capacity(kc_chans * 3),
                )
            },
            |(col, nz_bases), oy| {
                let row_base = oy * ow;
                for t in 0..num_16 {
                    let ox = t * 16;
                    let mut ic_start = 0usize;
                    while ic_start < c_in {
                        let ic_end = (ic_start + CONV3X3_KC_CHANS).min(c_in);
                        pack_3x3_s2_block::<16>(
                            input, ic_start, ic_end, h, w, oy, ox, skip_zeros, col, nz_bases,
                        );
                        unsafe {
                            gemm_tile16_to_chw_block(
                                p,
                                col,
                                nz_bases,
                                k_len,
                                ox,
                                out_ptr,
                                out_plane,
                                row_base,
                                ic_start == 0,
                                ic_end == c_in,
                            );
                        }
                        ic_start = ic_end;
                    }
                }
                if has_mid_8 {
                    let ox = num_16 * 16;
                    let col8 = &mut col[..kc_k * 8];
                    let mut ic_start = 0usize;
                    while ic_start < c_in {
                        let ic_end = (ic_start + CONV3X3_KC_CHANS).min(c_in);
                        pack_3x3_s2_block::<8>(
                            input, ic_start, ic_end, h, w, oy, ox, skip_zeros, col8, nz_bases,
                        );
                        unsafe {
                            gemm_tile8_to_chw_block(
                                p,
                                col8,
                                nz_bases,
                                k_len,
                                ox,
                                out_ptr,
                                out_plane,
                                row_base,
                                ic_start == 0,
                                ic_end == c_in,
                            );
                        }
                        ic_start = ic_end;
                    }
                }
                if has_tail_8 {
                    let ox = ow - 8;
                    let col8 = &mut col[..kc_k * 8];
                    let mut ic_start = 0usize;
                    while ic_start < c_in {
                        let ic_end = (ic_start + CONV3X3_KC_CHANS).min(c_in);
                        pack_3x3_s2_block::<8>(
                            input, ic_start, ic_end, h, w, oy, ox, skip_zeros, col8, nz_bases,
                        );
                        unsafe {
                            gemm_tile8_to_chw_block(
                                p,
                                col8,
                                nz_bases,
                                k_len,
                                ox,
                                out_ptr,
                                out_plane,
                                row_base,
                                ic_start == 0,
                                ic_end == c_in,
                            );
                        }
                        ic_start = ic_end;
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
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn gemm_4x16_packed_triples(
    w_packed: &[f32],
    col: &[f32],
    nz_bases: &[u32],
    k_len: usize,
    bias: [f32; 4],
    init_from_bias: bool,
    relu: bool,
    o0: &mut [f32],
    o1: &mut [f32],
    o2: &mut [f32],
    o3: &mut [f32],
) {
    if nz_bases.is_empty() {
        if init_from_bias {
            let b0 = if relu && bias[0] <= 0.0 { 0.0 } else { bias[0] };
            let b1 = if relu && bias[1] <= 0.0 { 0.0 } else { bias[1] };
            let b2 = if relu && bias[2] <= 0.0 { 0.0 } else { bias[2] };
            let b3 = if relu && bias[3] <= 0.0 { 0.0 } else { bias[3] };
            o0[..16].fill(b0);
            o1[..16].fill(b1);
            o2[..16].fill(b2);
            o3[..16].fill(b3);
        } else if relu {
            relu_slice(&mut o0[..16]);
            relu_slice(&mut o1[..16]);
            relu_slice(&mut o2[..16]);
            relu_slice(&mut o3[..16]);
        }
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        assert!(
            w_packed.len() >= k_len * 4
                && col.len() >= nz_bases.len() * 48
                && o0.len() >= 16
                && o1.len() >= 16
                && o2.len() >= 16
                && o3.len() >= 16
        );
        let (mut a0_0, mut a0_1, mut a0_2, mut a0_3);
        let (mut a1_0, mut a1_1, mut a1_2, mut a1_3);
        let (mut a2_0, mut a2_1, mut a2_2, mut a2_3);
        let (mut a3_0, mut a3_1, mut a3_2, mut a3_3);
        if init_from_bias {
            a0_0 = f32x4_splat(bias[0]);
            a0_1 = a0_0;
            a0_2 = a0_0;
            a0_3 = a0_0;
            a1_0 = f32x4_splat(bias[1]);
            a1_1 = a1_0;
            a1_2 = a1_0;
            a1_3 = a1_0;
            a2_0 = f32x4_splat(bias[2]);
            a2_1 = a2_0;
            a2_2 = a2_0;
            a2_3 = a2_0;
            a3_0 = f32x4_splat(bias[3]);
            a3_1 = a3_0;
            a3_2 = a3_0;
            a3_3 = a3_0;
        } else {
            unsafe {
                let p0 = o0.as_ptr();
                a0_0 = v128_load(p0.cast());
                a0_1 = v128_load(p0.add(4).cast());
                a0_2 = v128_load(p0.add(8).cast());
                a0_3 = v128_load(p0.add(12).cast());
                let p1 = o1.as_ptr();
                a1_0 = v128_load(p1.cast());
                a1_1 = v128_load(p1.add(4).cast());
                a1_2 = v128_load(p1.add(8).cast());
                a1_3 = v128_load(p1.add(12).cast());
                let p2 = o2.as_ptr();
                a2_0 = v128_load(p2.cast());
                a2_1 = v128_load(p2.add(4).cast());
                a2_2 = v128_load(p2.add(8).cast());
                a2_3 = v128_load(p2.add(12).cast());
                let p3 = o3.as_ptr();
                a3_0 = v128_load(p3.cast());
                a3_1 = v128_load(p3.add(4).cast());
                a3_2 = v128_load(p3.add(8).cast());
                a3_3 = v128_load(p3.add(12).cast());
            }
        }
        let mut cp = col.as_ptr();
        let wp = w_packed.as_ptr();
        macro_rules! step_k {
            ($c_ptr:expr, $w_ptr:expr) => {{
                let v0 = v128_load($c_ptr.cast());
                let v1 = v128_load($c_ptr.add(4).cast());
                let v2 = v128_load($c_ptr.add(8).cast());
                let v3 = v128_load($c_ptr.add(12).cast());
                let ww = v128_load($w_ptr.cast());
                let vw0 = i32x4_shuffle::<0, 0, 0, 0>(ww, ww);
                a0_0 = f32x4_add(a0_0, f32x4_mul(vw0, v0));
                a0_1 = f32x4_add(a0_1, f32x4_mul(vw0, v1));
                a0_2 = f32x4_add(a0_2, f32x4_mul(vw0, v2));
                a0_3 = f32x4_add(a0_3, f32x4_mul(vw0, v3));
                let vw1 = i32x4_shuffle::<1, 1, 1, 1>(ww, ww);
                a1_0 = f32x4_add(a1_0, f32x4_mul(vw1, v0));
                a1_1 = f32x4_add(a1_1, f32x4_mul(vw1, v1));
                a1_2 = f32x4_add(a1_2, f32x4_mul(vw1, v2));
                a1_3 = f32x4_add(a1_3, f32x4_mul(vw1, v3));
                let vw2 = i32x4_shuffle::<2, 2, 2, 2>(ww, ww);
                a2_0 = f32x4_add(a2_0, f32x4_mul(vw2, v0));
                a2_1 = f32x4_add(a2_1, f32x4_mul(vw2, v1));
                a2_2 = f32x4_add(a2_2, f32x4_mul(vw2, v2));
                a2_3 = f32x4_add(a2_3, f32x4_mul(vw2, v3));
                let vw3 = i32x4_shuffle::<3, 3, 3, 3>(ww, ww);
                a3_0 = f32x4_add(a3_0, f32x4_mul(vw3, v0));
                a3_1 = f32x4_add(a3_1, f32x4_mul(vw3, v1));
                a3_2 = f32x4_add(a3_2, f32x4_mul(vw3, v2));
                a3_3 = f32x4_add(a3_3, f32x4_mul(vw3, v3));
            }};
        }
        for &k_base in nz_bases {
            let k = k_base as usize;
            debug_assert!(k + 3 <= k_len);
            unsafe {
                let w_base = wp.add(k * 4);
                step_k!(cp, w_base);
                step_k!(cp.add(16), w_base.add(4));
                step_k!(cp.add(32), w_base.add(8));
                cp = cp.add(48);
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
            v128_store(p0.cast(), a0_0);
            v128_store(p0.add(4).cast(), a0_1);
            v128_store(p0.add(8).cast(), a0_2);
            v128_store(p0.add(12).cast(), a0_3);
            let p1 = o1.as_mut_ptr();
            v128_store(p1.cast(), a1_0);
            v128_store(p1.add(4).cast(), a1_1);
            v128_store(p1.add(8).cast(), a1_2);
            v128_store(p1.add(12).cast(), a1_3);
            let p2 = o2.as_mut_ptr();
            v128_store(p2.cast(), a2_0);
            v128_store(p2.add(4).cast(), a2_1);
            v128_store(p2.add(8).cast(), a2_2);
            v128_store(p2.add(12).cast(), a2_3);
            let p3 = o3.as_mut_ptr();
            v128_store(p3.cast(), a3_0);
            v128_store(p3.add(4).cast(), a3_1);
            v128_store(p3.add(8).cast(), a3_2);
            v128_store(p3.add(12).cast(), a3_3);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = k_len;
        let mut a0 = [0.0f32; 16];
        let mut a1 = [0.0f32; 16];
        let mut a2 = [0.0f32; 16];
        let mut a3 = [0.0f32; 16];
        if init_from_bias {
            a0.fill(bias[0]);
            a1.fill(bias[1]);
            a2.fill(bias[2]);
            a3.fill(bias[3]);
        } else {
            a0.copy_from_slice(&o0[..16]);
            a1.copy_from_slice(&o1[..16]);
            a2.copy_from_slice(&o2[..16]);
            a3.copy_from_slice(&o3[..16]);
        }
        for (idx, &k_base) in nz_bases.iter().enumerate() {
            let c_base = idx * 48;
            let w_base = (k_base as usize) * 4;
            for step in 0..3 {
                let c = &col[c_base + step * 16..c_base + (step + 1) * 16];
                let w4 = &w_packed[w_base + step * 4..w_base + (step + 1) * 4];
                let (v0, v1, v2, v3) = (w4[0], w4[1], w4[2], w4[3]);
                for j in 0..16 {
                    let x = c[j];
                    a0[j] += v0 * x;
                    a1[j] += v1 * x;
                    a2[j] += v2 * x;
                    a3[j] += v3 * x;
                }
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
fn gemm_1x16_triples(
    w: &[f32],
    col: &[f32],
    nz_bases: &[u32],
    bias: f32,
    init_from_bias: bool,
    relu: bool,
    o: &mut [f32],
) {
    let mut a = [0.0f32; 16];
    if init_from_bias {
        a.fill(bias);
    } else {
        a.copy_from_slice(&o[..16]);
    }
    for (idx, &k_base) in nz_bases.iter().enumerate() {
        let c_base = idx * 48;
        let kb = k_base as usize;
        for step in 0..3 {
            let c = &col[c_base + step * 16..c_base + (step + 1) * 16];
            let wk = w[kb + step];
            for j in 0..16 {
                a[j] += wk * c[j];
            }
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

/// 8-output-channel x 8-column register-blocked GEMM microkernel with optional bias init and ReLU.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn gemm_8x8_packed_triples(
    w_packed: &[f32],
    col: &[f32],
    nz_bases: &[u32],
    k_len: usize,
    bias: [f32; 8],
    init_from_bias: bool,
    relu: bool,
    mut outs: [&mut [f32]; 8],
) {
    if nz_bases.is_empty() {
        if init_from_bias {
            for r in 0..8 {
                let b = if relu && bias[r] <= 0.0 { 0.0 } else { bias[r] };
                outs[r][..8].fill(b);
            }
        } else if relu {
            for o in &mut outs {
                relu_slice(&mut o[..8]);
            }
        }
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        assert!(
            w_packed.len() >= k_len * 8
                && col.len() >= nz_bases.len() * 24
                && outs.iter().all(|o| o.len() >= 8)
        );
        let (mut a0_l, mut a0_h);
        let (mut a1_l, mut a1_h);
        let (mut a2_l, mut a2_h);
        let (mut a3_l, mut a3_h);
        let (mut a4_l, mut a4_h);
        let (mut a5_l, mut a5_h);
        let (mut a6_l, mut a6_h);
        let (mut a7_l, mut a7_h);
        if init_from_bias {
            a0_l = f32x4_splat(bias[0]);
            a0_h = a0_l;
            a1_l = f32x4_splat(bias[1]);
            a1_h = a1_l;
            a2_l = f32x4_splat(bias[2]);
            a2_h = a2_l;
            a3_l = f32x4_splat(bias[3]);
            a3_h = a3_l;
            a4_l = f32x4_splat(bias[4]);
            a4_h = a4_l;
            a5_l = f32x4_splat(bias[5]);
            a5_h = a5_l;
            a6_l = f32x4_splat(bias[6]);
            a6_h = a6_l;
            a7_l = f32x4_splat(bias[7]);
            a7_h = a7_l;
        } else {
            unsafe {
                a0_l = v128_load(outs[0].as_ptr().cast());
                a0_h = v128_load(outs[0].as_ptr().add(4).cast());
                a1_l = v128_load(outs[1].as_ptr().cast());
                a1_h = v128_load(outs[1].as_ptr().add(4).cast());
                a2_l = v128_load(outs[2].as_ptr().cast());
                a2_h = v128_load(outs[2].as_ptr().add(4).cast());
                a3_l = v128_load(outs[3].as_ptr().cast());
                a3_h = v128_load(outs[3].as_ptr().add(4).cast());
                a4_l = v128_load(outs[4].as_ptr().cast());
                a4_h = v128_load(outs[4].as_ptr().add(4).cast());
                a5_l = v128_load(outs[5].as_ptr().cast());
                a5_h = v128_load(outs[5].as_ptr().add(4).cast());
                a6_l = v128_load(outs[6].as_ptr().cast());
                a6_h = v128_load(outs[6].as_ptr().add(4).cast());
                a7_l = v128_load(outs[7].as_ptr().cast());
                a7_h = v128_load(outs[7].as_ptr().add(4).cast());
            }
        }
        let mut cp = col.as_ptr();
        let wp = w_packed.as_ptr();
        macro_rules! step_k8x8 {
            ($c_ptr:expr, $w_ptr:expr) => {{
                let vl = v128_load($c_ptr.cast());
                let vh = v128_load($c_ptr.add(4).cast());
                let ww0 = v128_load($w_ptr.cast());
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
                let ww1 = v128_load($w_ptr.add(4).cast());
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
            }};
        }
        for &k_base in nz_bases {
            let k = k_base as usize;
            debug_assert!(k + 3 <= k_len);
            unsafe {
                let w_base = wp.add(k * 8);
                step_k8x8!(cp, w_base);
                step_k8x8!(cp.add(8), w_base.add(8));
                step_k8x8!(cp.add(16), w_base.add(16));
                cp = cp.add(24);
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
            a4_l = f32x4_max(a4_l, z);
            a4_h = f32x4_max(a4_h, z);
            a5_l = f32x4_max(a5_l, z);
            a5_h = f32x4_max(a5_h, z);
            a6_l = f32x4_max(a6_l, z);
            a6_h = f32x4_max(a6_h, z);
            a7_l = f32x4_max(a7_l, z);
            a7_h = f32x4_max(a7_h, z);
        }
        unsafe {
            v128_store(outs[0].as_mut_ptr().cast(), a0_l);
            v128_store(outs[0].as_mut_ptr().add(4).cast(), a0_h);
            v128_store(outs[1].as_mut_ptr().cast(), a1_l);
            v128_store(outs[1].as_mut_ptr().add(4).cast(), a1_h);
            v128_store(outs[2].as_mut_ptr().cast(), a2_l);
            v128_store(outs[2].as_mut_ptr().add(4).cast(), a2_h);
            v128_store(outs[3].as_mut_ptr().cast(), a3_l);
            v128_store(outs[3].as_mut_ptr().add(4).cast(), a3_h);
            v128_store(outs[4].as_mut_ptr().cast(), a4_l);
            v128_store(outs[4].as_mut_ptr().add(4).cast(), a4_h);
            v128_store(outs[5].as_mut_ptr().cast(), a5_l);
            v128_store(outs[5].as_mut_ptr().add(4).cast(), a5_h);
            v128_store(outs[6].as_mut_ptr().cast(), a6_l);
            v128_store(outs[6].as_mut_ptr().add(4).cast(), a6_h);
            v128_store(outs[7].as_mut_ptr().cast(), a7_l);
            v128_store(outs[7].as_mut_ptr().add(4).cast(), a7_h);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = k_len;
        let mut a = [[0.0f32; 8]; 8];
        if init_from_bias {
            for r in 0..8 {
                a[r].fill(bias[r]);
            }
        } else {
            for r in 0..8 {
                a[r].copy_from_slice(&outs[r][..8]);
            }
        }
        for (idx, &k_base) in nz_bases.iter().enumerate() {
            let c_base = idx * 24;
            let w_base = (k_base as usize) * 8;
            for step in 0..3 {
                let c = &col[c_base + step * 8..c_base + (step + 1) * 8];
                let w8 = &w_packed[w_base + step * 8..w_base + (step + 1) * 8];
                for r in 0..8 {
                    let vr = w8[r];
                    for j in 0..8 {
                        a[r][j] += vr * c[j];
                    }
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
        for r in 0..8 {
            outs[r][..8].copy_from_slice(&a[r]);
        }
    }
}

/// 4-output-channel x 8-column register-blocked GEMM microkernel with optional bias init and ReLU.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn gemm_4x8_packed_triples(
    w_packed: &[f32],
    col: &[f32],
    nz_bases: &[u32],
    k_len: usize,
    bias: [f32; 4],
    init_from_bias: bool,
    relu: bool,
    o0: &mut [f32],
    o1: &mut [f32],
    o2: &mut [f32],
    o3: &mut [f32],
) {
    if nz_bases.is_empty() {
        if init_from_bias {
            let b0 = if relu && bias[0] <= 0.0 { 0.0 } else { bias[0] };
            let b1 = if relu && bias[1] <= 0.0 { 0.0 } else { bias[1] };
            let b2 = if relu && bias[2] <= 0.0 { 0.0 } else { bias[2] };
            let b3 = if relu && bias[3] <= 0.0 { 0.0 } else { bias[3] };
            o0[..8].fill(b0);
            o1[..8].fill(b1);
            o2[..8].fill(b2);
            o3[..8].fill(b3);
        } else if relu {
            relu_slice(&mut o0[..8]);
            relu_slice(&mut o1[..8]);
            relu_slice(&mut o2[..8]);
            relu_slice(&mut o3[..8]);
        }
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        assert!(
            w_packed.len() >= k_len * 4
                && col.len() >= nz_bases.len() * 24
                && o0.len() >= 8
                && o1.len() >= 8
                && o2.len() >= 8
                && o3.len() >= 8
        );
        let (mut a0_l, mut a0_h);
        let (mut a1_l, mut a1_h);
        let (mut a2_l, mut a2_h);
        let (mut a3_l, mut a3_h);
        if init_from_bias {
            a0_l = f32x4_splat(bias[0]);
            a0_h = a0_l;
            a1_l = f32x4_splat(bias[1]);
            a1_h = a1_l;
            a2_l = f32x4_splat(bias[2]);
            a2_h = a2_l;
            a3_l = f32x4_splat(bias[3]);
            a3_h = a3_l;
        } else {
            unsafe {
                a0_l = v128_load(o0.as_ptr() as *const _);
                a0_h = v128_load(o0.as_ptr().add(4) as *const _);
                a1_l = v128_load(o1.as_ptr() as *const _);
                a1_h = v128_load(o1.as_ptr().add(4) as *const _);
                a2_l = v128_load(o2.as_ptr() as *const _);
                a2_h = v128_load(o2.as_ptr().add(4) as *const _);
                a3_l = v128_load(o3.as_ptr() as *const _);
                a3_h = v128_load(o3.as_ptr().add(4) as *const _);
            }
        }

        let mut cp = col.as_ptr();
        let wp = w_packed.as_ptr();

        macro_rules! step_k8 {
            ($c_ptr:expr, $w_ptr:expr) => {{
                let vl = v128_load($c_ptr as *const _);
                let vh = v128_load($c_ptr.add(4) as *const _);
                let ww = v128_load($w_ptr as *const _);

                let vw0 = i32x4_shuffle::<0, 0, 0, 0>(ww, ww);
                a0_l = f32x4_add(a0_l, f32x4_mul(vw0, vl));
                a0_h = f32x4_add(a0_h, f32x4_mul(vw0, vh));

                let vw1 = i32x4_shuffle::<1, 1, 1, 1>(ww, ww);
                a1_l = f32x4_add(a1_l, f32x4_mul(vw1, vl));
                a1_h = f32x4_add(a1_h, f32x4_mul(vw1, vh));

                let vw2 = i32x4_shuffle::<2, 2, 2, 2>(ww, ww);
                a2_l = f32x4_add(a2_l, f32x4_mul(vw2, vl));
                a2_h = f32x4_add(a2_h, f32x4_mul(vw2, vh));

                let vw3 = i32x4_shuffle::<3, 3, 3, 3>(ww, ww);
                a3_l = f32x4_add(a3_l, f32x4_mul(vw3, vl));
                a3_h = f32x4_add(a3_h, f32x4_mul(vw3, vh));
            }};
        }

        for &k_base in nz_bases {
            let k = k_base as usize;
            debug_assert!(k + 3 <= k_len);
            unsafe {
                let w_base = wp.add(k * 4);
                step_k8!(cp, w_base);
                step_k8!(cp.add(8), w_base.add(4));
                step_k8!(cp.add(16), w_base.add(8));
                cp = cp.add(24);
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
        let _ = k_len;
        let mut a0 = [0.0f32; 8];
        let mut a1 = [0.0f32; 8];
        let mut a2 = [0.0f32; 8];
        let mut a3 = [0.0f32; 8];
        if init_from_bias {
            a0.fill(bias[0]);
            a1.fill(bias[1]);
            a2.fill(bias[2]);
            a3.fill(bias[3]);
        } else {
            a0.copy_from_slice(&o0[..8]);
            a1.copy_from_slice(&o1[..8]);
            a2.copy_from_slice(&o2[..8]);
            a3.copy_from_slice(&o3[..8]);
        }
        for (idx, &k_base) in nz_bases.iter().enumerate() {
            let c_base = idx * 24;
            let w_base = (k_base as usize) * 4;
            for step in 0..3 {
                let c = &col[c_base + step * 8..c_base + (step + 1) * 8];
                let w4 = &w_packed[w_base + step * 4..w_base + (step + 1) * 4];
                let v0 = w4[0];
                let v1 = w4[1];
                let v2 = w4[2];
                let v3 = w4[3];
                for j in 0..8 {
                    let x = c[j];
                    a0[j] += v0 * x;
                    a1[j] += v1 * x;
                    a2[j] += v2 * x;
                    a3[j] += v3 * x;
                }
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
fn gemm_1x8_triples(
    w: &[f32],
    col: &[f32],
    nz_bases: &[u32],
    bias: f32,
    init_from_bias: bool,
    relu: bool,
    o: &mut [f32],
) {
    let mut a = [0.0f32; 8];
    if init_from_bias {
        a.fill(bias);
    } else {
        a.copy_from_slice(&o[..8]);
    }
    for (idx, &k_base) in nz_bases.iter().enumerate() {
        let c_base = idx * 24;
        let kb = k_base as usize;
        for step in 0..3 {
            let c = &col[c_base + step * 8..c_base + (step + 1) * 8];
            let wk = w[kb + step];
            for j in 0..8 {
                a[j] += wk * c[j];
            }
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
    assert!(input.len() >= in_len);
    assert!(p.w.len() >= w_len);
    assert!(p.b.len() >= c_out);
    let mut out = vec![0.0f32; out_len];
    let out_ptr = ChwOutPtr(out.as_mut_ptr());
    let num_16 = w / 16;
    let has_mid_8 = (w - num_16 * 16) >= 8;
    let has_tail_8 = !w.is_multiple_of(8);
    let kc_chans = p.c_in.min(CONV3X3_KC_CHANS);
    let kc_k = kc_chans * 9;
    let tile_len = if num_16 > 0 { kc_k * 16 } else { kc_k * 8 };
    let skip_zeros = p.all_weights_finite;
    (0..h).into_par_iter().for_each_init(
        || {
            (
                vec![0.0f32; tile_len],
                Vec::<u32>::with_capacity(kc_chans * 3),
            )
        },
        |(col, nz_bases), y| {
            let row_base = y * w;
            for t in 0..num_16 {
                let x = t * 16;
                let mut ic_start = 0usize;
                while ic_start < p.c_in {
                    let ic_end = (ic_start + CONV3X3_KC_CHANS).min(p.c_in);
                    pack_3x3_s1_block::<16>(
                        input, ic_start, ic_end, h, w, y, x, skip_zeros, col, nz_bases,
                    );
                    unsafe {
                        gemm_tile16_to_chw_block(
                            p,
                            col,
                            nz_bases,
                            k_len,
                            x,
                            out_ptr,
                            plane,
                            row_base,
                            ic_start == 0,
                            ic_end == p.c_in,
                        );
                    }
                    ic_start = ic_end;
                }
            }
            if has_mid_8 {
                let x = num_16 * 16;
                let col8 = &mut col[..kc_k * 8];
                let mut ic_start = 0usize;
                while ic_start < p.c_in {
                    let ic_end = (ic_start + CONV3X3_KC_CHANS).min(p.c_in);
                    pack_3x3_s1_block::<8>(
                        input, ic_start, ic_end, h, w, y, x, skip_zeros, col8, nz_bases,
                    );
                    unsafe {
                        gemm_tile8_to_chw_block(
                            p,
                            col8,
                            nz_bases,
                            k_len,
                            x,
                            out_ptr,
                            plane,
                            row_base,
                            ic_start == 0,
                            ic_end == p.c_in,
                        );
                    }
                    ic_start = ic_end;
                }
            }
            if has_tail_8 {
                let x = w - 8;
                let col8 = &mut col[..kc_k * 8];
                let mut ic_start = 0usize;
                while ic_start < p.c_in {
                    let ic_end = (ic_start + CONV3X3_KC_CHANS).min(p.c_in);
                    pack_3x3_s1_block::<8>(
                        input, ic_start, ic_end, h, w, y, x, skip_zeros, col8, nz_bases,
                    );
                    unsafe {
                        gemm_tile8_to_chw_block(
                            p,
                            col8,
                            nz_bases,
                            k_len,
                            x,
                            out_ptr,
                            plane,
                            row_base,
                            ic_start == 0,
                            ic_end == p.c_in,
                        );
                    }
                    ic_start = ic_end;
                }
            }
        },
    );
    out
}

/// Fused single-pass 3x3 depthwise convolution row with bias and ReLU, matching
/// the exact IEEE f32 addition tree of `bias + top + mid + bot -> max(0.0)`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn dw_3x3_fused_row_relu(
    o_row: &mut [f32],
    top: Option<&[f32]>,
    mid: &[f32],
    bot: Option<&[f32]>,
    w: &[f32; 9],
    bias: f32,
) {
    let width = o_row.len();
    if width == 0 {
        return;
    }
    if width == 1 {
        let mut acc = bias;
        if let Some(t) = top {
            acc += w[1] * t[0];
        }
        acc += w[4] * mid[0];
        if let Some(b) = bot {
            acc += w[7] * b[0];
        }
        o_row[0] = if acc > 0.0 { acc } else { 0.0 };
        return;
    }
    // Left boundary x = 0.
    {
        let mut acc = bias;
        if let Some(t) = top {
            acc += w[1] * t[0] + w[2] * t[1];
        }
        acc += w[4] * mid[0] + w[5] * mid[1];
        if let Some(b) = bot {
            acc += w[7] * b[0] + w[8] * b[1];
        }
        o_row[0] = if acc > 0.0 { acc } else { 0.0 };
    }
    let mut x = 1usize;
    let end = width - 1;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, v128_load, v128_store,
        };
        let vbias = f32x4_splat(bias);
        let vzero = f32x4_splat(0.0);
        let vw3 = f32x4_splat(w[3]);
        let vw4 = f32x4_splat(w[4]);
        let vw5 = f32x4_splat(w[5]);
        let mp = mid.as_ptr();
        let op = o_row.as_mut_ptr();
        match (top, bot) {
            (Some(t), Some(b)) => {
                let vw0 = f32x4_splat(w[0]);
                let vw1 = f32x4_splat(w[1]);
                let vw2 = f32x4_splat(w[2]);
                let vw6 = f32x4_splat(w[6]);
                let vw7 = f32x4_splat(w[7]);
                let vw8 = f32x4_splat(w[8]);
                let tp = t.as_ptr();
                let bp = b.as_ptr();
                while x + 4 <= end {
                    unsafe {
                        let tl = v128_load(tp.add(x - 1) as *const _);
                        let tm = v128_load(tp.add(x) as *const _);
                        let tr = v128_load(tp.add(x + 1) as *const _);
                        let t_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw0, tl), f32x4_mul(vw1, tm)),
                            f32x4_mul(vw2, tr),
                        );
                        let mut acc = f32x4_add(vbias, t_sum);

                        let ml = v128_load(mp.add(x - 1) as *const _);
                        let mm = v128_load(mp.add(x) as *const _);
                        let mr = v128_load(mp.add(x + 1) as *const _);
                        let m_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw3, ml), f32x4_mul(vw4, mm)),
                            f32x4_mul(vw5, mr),
                        );
                        acc = f32x4_add(acc, m_sum);

                        let bl = v128_load(bp.add(x - 1) as *const _);
                        let bm = v128_load(bp.add(x) as *const _);
                        let br = v128_load(bp.add(x + 1) as *const _);
                        let b_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw6, bl), f32x4_mul(vw7, bm)),
                            f32x4_mul(vw8, br),
                        );
                        acc = f32x4_add(acc, b_sum);
                        v128_store(op.add(x) as *mut _, f32x4_max(acc, vzero));
                    }
                    x += 4;
                }
            }
            (None, Some(b)) => {
                let vw6 = f32x4_splat(w[6]);
                let vw7 = f32x4_splat(w[7]);
                let vw8 = f32x4_splat(w[8]);
                let bp = b.as_ptr();
                while x + 4 <= end {
                    unsafe {
                        let ml = v128_load(mp.add(x - 1) as *const _);
                        let mm = v128_load(mp.add(x) as *const _);
                        let mr = v128_load(mp.add(x + 1) as *const _);
                        let m_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw3, ml), f32x4_mul(vw4, mm)),
                            f32x4_mul(vw5, mr),
                        );
                        let mut acc = f32x4_add(vbias, m_sum);

                        let bl = v128_load(bp.add(x - 1) as *const _);
                        let bm = v128_load(bp.add(x) as *const _);
                        let br = v128_load(bp.add(x + 1) as *const _);
                        let b_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw6, bl), f32x4_mul(vw7, bm)),
                            f32x4_mul(vw8, br),
                        );
                        acc = f32x4_add(acc, b_sum);
                        v128_store(op.add(x) as *mut _, f32x4_max(acc, vzero));
                    }
                    x += 4;
                }
            }
            (Some(t), None) => {
                let vw0 = f32x4_splat(w[0]);
                let vw1 = f32x4_splat(w[1]);
                let vw2 = f32x4_splat(w[2]);
                let tp = t.as_ptr();
                while x + 4 <= end {
                    unsafe {
                        let tl = v128_load(tp.add(x - 1) as *const _);
                        let tm = v128_load(tp.add(x) as *const _);
                        let tr = v128_load(tp.add(x + 1) as *const _);
                        let t_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw0, tl), f32x4_mul(vw1, tm)),
                            f32x4_mul(vw2, tr),
                        );
                        let mut acc = f32x4_add(vbias, t_sum);

                        let ml = v128_load(mp.add(x - 1) as *const _);
                        let mm = v128_load(mp.add(x) as *const _);
                        let mr = v128_load(mp.add(x + 1) as *const _);
                        let m_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw3, ml), f32x4_mul(vw4, mm)),
                            f32x4_mul(vw5, mr),
                        );
                        acc = f32x4_add(acc, m_sum);
                        v128_store(op.add(x) as *mut _, f32x4_max(acc, vzero));
                    }
                    x += 4;
                }
            }
            (None, None) => {
                while x + 4 <= end {
                    unsafe {
                        let ml = v128_load(mp.add(x - 1) as *const _);
                        let mm = v128_load(mp.add(x) as *const _);
                        let mr = v128_load(mp.add(x + 1) as *const _);
                        let m_sum = f32x4_add(
                            f32x4_add(f32x4_mul(vw3, ml), f32x4_mul(vw4, mm)),
                            f32x4_mul(vw5, mr),
                        );
                        let acc = f32x4_add(vbias, m_sum);
                        v128_store(op.add(x) as *mut _, f32x4_max(acc, vzero));
                    }
                    x += 4;
                }
            }
        }
    }
    match (top, bot) {
        (Some(t), Some(b)) => {
            while x < end {
                let mut acc = bias;
                acc += w[0] * t[x - 1] + w[1] * t[x] + w[2] * t[x + 1];
                acc += w[3] * mid[x - 1] + w[4] * mid[x] + w[5] * mid[x + 1];
                acc += w[6] * b[x - 1] + w[7] * b[x] + w[8] * b[x + 1];
                o_row[x] = if acc > 0.0 { acc } else { 0.0 };
                x += 1;
            }
        }
        (None, Some(b)) => {
            while x < end {
                let mut acc = bias;
                acc += w[3] * mid[x - 1] + w[4] * mid[x] + w[5] * mid[x + 1];
                acc += w[6] * b[x - 1] + w[7] * b[x] + w[8] * b[x + 1];
                o_row[x] = if acc > 0.0 { acc } else { 0.0 };
                x += 1;
            }
        }
        (Some(t), None) => {
            while x < end {
                let mut acc = bias;
                acc += w[0] * t[x - 1] + w[1] * t[x] + w[2] * t[x + 1];
                acc += w[3] * mid[x - 1] + w[4] * mid[x] + w[5] * mid[x + 1];
                o_row[x] = if acc > 0.0 { acc } else { 0.0 };
                x += 1;
            }
        }
        (None, None) => {
            while x < end {
                let acc = bias + (w[3] * mid[x - 1] + w[4] * mid[x] + w[5] * mid[x + 1]);
                o_row[x] = if acc > 0.0 { acc } else { 0.0 };
                x += 1;
            }
        }
    }
    // Right boundary x = width - 1.
    {
        let mut acc = bias;
        if let Some(t) = top {
            acc += w[0] * t[end - 1] + w[1] * t[end];
        }
        acc += w[3] * mid[end - 1] + w[4] * mid[end];
        if let Some(b) = bot {
            acc += w[6] * b[end - 1] + w[7] * b[end];
        }
        o_row[end] = if acc > 0.0 { acc } else { 0.0 };
    }
}

pub fn dw_conv2d_3x3_s1_relu(input: &[f32], h: usize, w: usize, p: &ConvParams) -> Vec<f32> {
    let plane = h * w;
    let mut out = vec![0.0f32; p.c_out * plane];
    out.par_chunks_mut(plane)
        .enumerate()
        .for_each(|(c, o_slice)| {
            let in_c = &input[c * plane..(c + 1) * plane];
            let wb = c * 9;
            let weights: [f32; 9] = p.w[wb..wb + 9].try_into().expect("3x3 dw weights");
            let bias = p.b[c];
            for y in 0..h {
                let o_row = &mut o_slice[y * w..(y + 1) * w];
                let top = (y > 0).then(|| &in_c[(y - 1) * w..y * w]);
                let mid = &in_c[y * w..(y + 1) * w];
                let bot = (y + 1 < h).then(|| &in_c[(y + 1) * w..(y + 2) * w]);
                dw_3x3_fused_row_relu(o_row, top, mid, bot, &weights, bias);
            }
        });
    out
}

/// Register-accumulated 4-output-channel x 16-spatial-element 1x1 convolution microkernel.
/// Reads contiguous pre-packed weights `[c_in, 4]` and keeps 4 output channels x 16 spatial
/// lanes in registers across the ascending `ic` loop with exact IEEE f32 semantics.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn conv1x1_4oc_16px(
    input: &[f32],
    c_in: usize,
    plane: usize,
    offset: usize,
    w_packed: &[f32],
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
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        assert!(
            offset + 16 <= plane
                && input.len() >= c_in.saturating_mul(plane)
                && w_packed.len() >= c_in * 4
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

        let mut sp = unsafe { input.as_ptr().add(offset) };
        let mut wp = w_packed.as_ptr();
        let mut ic = 0usize;

        macro_rules! step_ic16 {
            ($s_ptr:expr, $w_ptr:expr) => {{
                let v0 = v128_load($s_ptr as *const _);
                let v1 = v128_load($s_ptr.add(4) as *const _);
                let v2 = v128_load($s_ptr.add(8) as *const _);
                let v3 = v128_load($s_ptr.add(12) as *const _);
                let ww = v128_load($w_ptr as *const _);

                let vw0 = i32x4_shuffle::<0, 0, 0, 0>(ww, ww);
                a0_0 = f32x4_add(a0_0, f32x4_mul(vw0, v0));
                a0_1 = f32x4_add(a0_1, f32x4_mul(vw0, v1));
                a0_2 = f32x4_add(a0_2, f32x4_mul(vw0, v2));
                a0_3 = f32x4_add(a0_3, f32x4_mul(vw0, v3));

                let vw1 = i32x4_shuffle::<1, 1, 1, 1>(ww, ww);
                a1_0 = f32x4_add(a1_0, f32x4_mul(vw1, v0));
                a1_1 = f32x4_add(a1_1, f32x4_mul(vw1, v1));
                a1_2 = f32x4_add(a1_2, f32x4_mul(vw1, v2));
                a1_3 = f32x4_add(a1_3, f32x4_mul(vw1, v3));

                let vw2 = i32x4_shuffle::<2, 2, 2, 2>(ww, ww);
                a2_0 = f32x4_add(a2_0, f32x4_mul(vw2, v0));
                a2_1 = f32x4_add(a2_1, f32x4_mul(vw2, v1));
                a2_2 = f32x4_add(a2_2, f32x4_mul(vw2, v2));
                a2_3 = f32x4_add(a2_3, f32x4_mul(vw2, v3));

                let vw3 = i32x4_shuffle::<3, 3, 3, 3>(ww, ww);
                a3_0 = f32x4_add(a3_0, f32x4_mul(vw3, v0));
                a3_1 = f32x4_add(a3_1, f32x4_mul(vw3, v1));
                a3_2 = f32x4_add(a3_2, f32x4_mul(vw3, v2));
                a3_3 = f32x4_add(a3_3, f32x4_mul(vw3, v3));
            }};
        }

        while ic + 2 <= c_in {
            unsafe {
                step_ic16!(sp, wp);
                let sp1 = sp.add(plane);
                step_ic16!(sp1, wp.add(4));
                sp = sp1.add(plane);
                wp = wp.add(8);
            }
            ic = ic.wrapping_add(2);
        }
        if ic < c_in {
            unsafe {
                step_ic16!(sp, wp);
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
        for (ic, w4) in w_packed[..c_in * 4].chunks_exact(4).enumerate() {
            let src = &input[ic * plane + offset..ic * plane + offset + 16];
            let v0 = w4[0];
            let v1 = w4[1];
            let v2 = w4[2];
            let v3 = w4[3];
            for j in 0..16 {
                let s = src[j];
                a0[j] += v0 * s;
                a1[j] += v1 * s;
                a2[j] += v2 * s;
                a3[j] += v3 * s;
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

/// Register-accumulated 4-output-channel x 8-spatial-element 1x1 convolution microkernel.
/// Reads contiguous pre-packed weights `[c_in, 4]` and keeps 4 output channels x 8 spatial
/// lanes in registers across the ascending `ic` loop with exact IEEE f32 semantics.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn conv1x1_4oc_8px(
    input: &[f32],
    c_in: usize,
    plane: usize,
    offset: usize,
    w_packed: &[f32],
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
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        assert!(
            offset + 8 <= plane
                && input.len() >= c_in.saturating_mul(plane)
                && w_packed.len() >= c_in * 4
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

        let mut sp = unsafe { input.as_ptr().add(offset) };
        let mut wp = w_packed.as_ptr();
        let mut ic = 0usize;

        macro_rules! step_ic8 {
            ($s_ptr:expr, $w_ptr:expr) => {{
                let vl = v128_load($s_ptr as *const _);
                let vh = v128_load($s_ptr.add(4) as *const _);
                let ww = v128_load($w_ptr as *const _);

                let vw0 = i32x4_shuffle::<0, 0, 0, 0>(ww, ww);
                a0_l = f32x4_add(a0_l, f32x4_mul(vw0, vl));
                a0_h = f32x4_add(a0_h, f32x4_mul(vw0, vh));

                let vw1 = i32x4_shuffle::<1, 1, 1, 1>(ww, ww);
                a1_l = f32x4_add(a1_l, f32x4_mul(vw1, vl));
                a1_h = f32x4_add(a1_h, f32x4_mul(vw1, vh));

                let vw2 = i32x4_shuffle::<2, 2, 2, 2>(ww, ww);
                a2_l = f32x4_add(a2_l, f32x4_mul(vw2, vl));
                a2_h = f32x4_add(a2_h, f32x4_mul(vw2, vh));

                let vw3 = i32x4_shuffle::<3, 3, 3, 3>(ww, ww);
                a3_l = f32x4_add(a3_l, f32x4_mul(vw3, vl));
                a3_h = f32x4_add(a3_h, f32x4_mul(vw3, vh));
            }};
        }

        while ic + 2 <= c_in {
            unsafe {
                step_ic8!(sp, wp);
                let sp1 = sp.add(plane);
                step_ic8!(sp1, wp.add(4));
                sp = sp1.add(plane);
                wp = wp.add(8);
            }
            ic = ic.wrapping_add(2);
        }
        if ic < c_in {
            unsafe {
                step_ic8!(sp, wp);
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
        for (ic, w4) in w_packed[..c_in * 4].chunks_exact(4).enumerate() {
            let src = &input[ic * plane + offset..ic * plane + offset + 8];
            let v0 = w4[0];
            let v1 = w4[1];
            let v2 = w4[2];
            let v3 = w4[3];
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

/// Register-accumulated 8-output-channel x 8-spatial-element 1x1 convolution microkernel.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn conv1x1_8oc_8px(
    input: &[f32],
    c_in: usize,
    plane: usize,
    offset: usize,
    w_packed: &[f32],
    bias: [f32; 8],
    relu: bool,
    outs: [&mut [f32]; 8],
) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_max, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
        };
        assert!(
            offset + 8 <= plane
                && input.len() >= c_in.saturating_mul(plane)
                && w_packed.len() >= c_in * 8
                && outs.iter().all(|o| o.len() >= 8)
        );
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

        let mut sp = unsafe { input.as_ptr().add(offset) };
        let mut wp = w_packed.as_ptr();
        let mut ic = 0usize;

        macro_rules! step_ic8x8 {
            ($s_ptr:expr, $w_ptr:expr) => {{
                let vl = v128_load($s_ptr.cast());
                let vh = v128_load($s_ptr.add(4).cast());
                let ww0 = v128_load($w_ptr.cast());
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
                let ww1 = v128_load($w_ptr.add(4).cast());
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
            }};
        }

        while ic + 2 <= c_in {
            unsafe {
                step_ic8x8!(sp, wp);
                let sp1 = sp.add(plane);
                step_ic8x8!(sp1, wp.add(8));
                sp = sp1.add(plane);
                wp = wp.add(16);
            }
            ic = ic.wrapping_add(2);
        }
        if ic < c_in {
            unsafe {
                step_ic8x8!(sp, wp);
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
            a4_l = f32x4_max(a4_l, z);
            a4_h = f32x4_max(a4_h, z);
            a5_l = f32x4_max(a5_l, z);
            a5_h = f32x4_max(a5_h, z);
            a6_l = f32x4_max(a6_l, z);
            a6_h = f32x4_max(a6_h, z);
            a7_l = f32x4_max(a7_l, z);
            a7_h = f32x4_max(a7_h, z);
        }
        unsafe {
            v128_store(outs[0].as_mut_ptr().cast(), a0_l);
            v128_store(outs[0].as_mut_ptr().add(4).cast(), a0_h);
            v128_store(outs[1].as_mut_ptr().cast(), a1_l);
            v128_store(outs[1].as_mut_ptr().add(4).cast(), a1_h);
            v128_store(outs[2].as_mut_ptr().cast(), a2_l);
            v128_store(outs[2].as_mut_ptr().add(4).cast(), a2_h);
            v128_store(outs[3].as_mut_ptr().cast(), a3_l);
            v128_store(outs[3].as_mut_ptr().add(4).cast(), a3_h);
            v128_store(outs[4].as_mut_ptr().cast(), a4_l);
            v128_store(outs[4].as_mut_ptr().add(4).cast(), a4_h);
            v128_store(outs[5].as_mut_ptr().cast(), a5_l);
            v128_store(outs[5].as_mut_ptr().add(4).cast(), a5_h);
            v128_store(outs[6].as_mut_ptr().cast(), a6_l);
            v128_store(outs[6].as_mut_ptr().add(4).cast(), a6_h);
            v128_store(outs[7].as_mut_ptr().cast(), a7_l);
            v128_store(outs[7].as_mut_ptr().add(4).cast(), a7_h);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut a = [[0.0f32; 8]; 8];
        for r in 0..8 {
            a[r].fill(bias[r]);
        }
        for (ic, w8) in w_packed[..c_in * 8].chunks_exact(8).enumerate() {
            let src = &input[ic * plane + offset..ic * plane + offset + 8];
            for r in 0..8 {
                let vr = w8[r];
                for j in 0..8 {
                    a[r][j] += vr * src[j];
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
        for r in 0..8 {
            outs[r][..8].copy_from_slice(&a[r]);
        }
    }
}

pub fn conv2d_1x1(input: &[f32], h: usize, w: usize, p: &ConvParams, relu: bool) -> Vec<f32> {
    let plane = h * w;
    if plane == 0 || p.c_out == 0 {
        return Vec::new();
    }
    let mut out = vec![0.0f32; p.c_out * plane];
    let blocks8 = p.c_out / 8;
    let (head8, tail) = out.split_at_mut(blocks8 * 8 * plane);
    head8
        .par_chunks_mut(8 * plane)
        .enumerate()
        .for_each(|(block_idx, block)| {
            let oc_base = block_idx * 8;
            let (o0_all, rest) = block.split_at_mut(plane);
            let (o1_all, rest) = rest.split_at_mut(plane);
            let (o2_all, rest) = rest.split_at_mut(plane);
            let (o3_all, rest) = rest.split_at_mut(plane);
            let (o4_all, rest) = rest.split_at_mut(plane);
            let (o5_all, rest) = rest.split_at_mut(plane);
            let (o6_all, o7_all) = rest.split_at_mut(plane);
            let wp = &p.w_packed_8[block_idx * p.c_in * 8..(block_idx + 1) * p.c_in * 8];
            let bias = [
                p.b[oc_base],
                p.b[oc_base + 1],
                p.b[oc_base + 2],
                p.b[oc_base + 3],
                p.b[oc_base + 4],
                p.b[oc_base + 5],
                p.b[oc_base + 6],
                p.b[oc_base + 7],
            ];
            let mut offset = 0usize;
            while offset + 8 <= plane {
                conv1x1_8oc_8px(
                    input,
                    p.c_in,
                    plane,
                    offset,
                    wp,
                    bias,
                    relu,
                    [
                        &mut o0_all[offset..offset + 8],
                        &mut o1_all[offset..offset + 8],
                        &mut o2_all[offset..offset + 8],
                        &mut o3_all[offset..offset + 8],
                        &mut o4_all[offset..offset + 8],
                        &mut o5_all[offset..offset + 8],
                        &mut o6_all[offset..offset + 8],
                        &mut o7_all[offset..offset + 8],
                    ],
                );
                offset += 8;
            }
            if offset < plane {
                let o0 = &mut o0_all[offset..plane];
                let o1 = &mut o1_all[offset..plane];
                let o2 = &mut o2_all[offset..plane];
                let o3 = &mut o3_all[offset..plane];
                let o4 = &mut o4_all[offset..plane];
                let o5 = &mut o5_all[offset..plane];
                let o6 = &mut o6_all[offset..plane];
                let o7 = &mut o7_all[offset..plane];
                o0.fill(bias[0]);
                o1.fill(bias[1]);
                o2.fill(bias[2]);
                o3.fill(bias[3]);
                o4.fill(bias[4]);
                o5.fill(bias[5]);
                o6.fill(bias[6]);
                o7.fill(bias[7]);
                for (ic, w8) in wp.chunks_exact(8).enumerate() {
                    let src = &input[ic * plane + offset..ic * plane + plane];
                    add_1x1_4oc(o0, o1, o2, o3, src, [w8[0], w8[1], w8[2], w8[3]]);
                    add_1x1_4oc(o4, o5, o6, o7, src, [w8[4], w8[5], w8[6], w8[7]]);
                }
                if relu {
                    relu_slice(o0);
                    relu_slice(o1);
                    relu_slice(o2);
                    relu_slice(o3);
                    relu_slice(o4);
                    relu_slice(o5);
                    relu_slice(o6);
                    relu_slice(o7);
                }
            }
        });
    let tail_oc_start = blocks8 * 8;
    tail.par_chunks_mut(4 * plane)
        .enumerate()
        .for_each(|(sub_idx, block)| {
            let oc_base = tail_oc_start + sub_idx * 4;
            let count = (p.c_out - oc_base).min(4);
            if count == 4 {
                let b4 = oc_base / 4;
                let (o0_all, rest) = block.split_at_mut(plane);
                let (o1_all, rest) = rest.split_at_mut(plane);
                let (o2_all, o3_all) = rest.split_at_mut(plane);
                let wp = &p.w_packed_4[b4 * p.c_in * 4..(b4 + 1) * p.c_in * 4];
                let bias = [
                    p.b[oc_base],
                    p.b[oc_base + 1],
                    p.b[oc_base + 2],
                    p.b[oc_base + 3],
                ];
                let mut offset = 0usize;
                while offset + 16 <= plane {
                    conv1x1_4oc_16px(
                        input,
                        p.c_in,
                        plane,
                        offset,
                        wp,
                        bias,
                        relu,
                        &mut o0_all[offset..offset + 16],
                        &mut o1_all[offset..offset + 16],
                        &mut o2_all[offset..offset + 16],
                        &mut o3_all[offset..offset + 16],
                    );
                    offset += 16;
                }
                while offset + 8 <= plane {
                    conv1x1_4oc_8px(
                        input,
                        p.c_in,
                        plane,
                        offset,
                        wp,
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
                    for (ic, w4) in wp.chunks_exact(4).enumerate() {
                        let src = &input[ic * plane + offset..ic * plane + plane];
                        add_1x1_4oc(o0, o1, o2, o3, src, [w4[0], w4[1], w4[2], w4[3]]);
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
    if !blk.use_res {
        return conv2d_1x1(&dw, h, w, &blk.pw, true);
    }
    let mut pw = conv2d_1x1(&dw, h, w, &blk.pw, false);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_add, f32x4_max, f32x4_splat, v128_load, v128_store};
        let n = pw.len().min(input.len());
        let zero = f32x4_splat(0.0);
        let dp = pw.as_mut_ptr();
        let sp = input.as_ptr();
        let mut i = 0usize;
        while i + 4 <= n {
            unsafe {
                let d = v128_load(dp.add(i) as *const _);
                let s = v128_load(sp.add(i) as *const _);
                v128_store(dp.add(i) as *mut _, f32x4_max(f32x4_add(d, s), zero));
            }
            i += 4;
        }
        while i < n {
            let v = pw[i] + input[i];
            pw[i] = if v > 0.0 { v } else { 0.0 };
            i += 1;
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for (dst, &src) in pw.iter_mut().zip(input.iter()) {
            let v = *dst + src;
            *dst = if v > 0.0 { v } else { 0.0 };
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
            let mut ox = 0usize;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::{f32x4_max, i32x4_shuffle, v128_load, v128_store};
                let p0 = r0.as_ptr();
                let p1 = r1.as_ptr();
                let op = o_row.as_mut_ptr();
                while ox + 4 <= ow {
                    let x = ox * 2;
                    unsafe {
                        let a0 = v128_load(p0.add(x).cast());
                        let b0 = v128_load(p0.add(x + 4).cast());
                        let a1 = v128_load(p1.add(x).cast());
                        let b1 = v128_load(p1.add(x + 4).cast());
                        let e0 = i32x4_shuffle::<0, 2, 4, 6>(a0, b0);
                        let o0 = i32x4_shuffle::<1, 3, 5, 7>(a0, b0);
                        let e1 = i32x4_shuffle::<0, 2, 4, 6>(a1, b1);
                        let o1 = i32x4_shuffle::<1, 3, 5, 7>(a1, b1);
                        let m = f32x4_max(f32x4_max(f32x4_max(e0, o0), e1), o1);
                        v128_store(op.add(ox).cast(), m);
                    }
                    ox += 4;
                }
            }
            while ox < ow {
                let x = ox * 2;
                o_row[ox] = r0[x].max(r0[x + 1]).max(r1[x]).max(r1[x + 1]);
                ox += 1;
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
    let upsample_row = |o_row: &mut [f32], r0: &[f32], r1: &[f32], wy0: f32, wy1: f32| {
        let x1_0 = 1usize.min(w - 1);
        let top0 = r0[0] * 1.0 + r0[x1_0] * 0.0;
        let bot0 = r1[0] * 1.0 + r1[x1_0] * 0.0;
        o_row[0] = top0 * wy0 + bot0 * wy1;
        let mut x = 0usize;
        let last_pair = w - 1;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{
                f32x4_add, f32x4_mul, f32x4_splat, i32x4_shuffle, v128_load, v128_store,
            };
            let v75 = f32x4_splat(0.75);
            let v25 = f32x4_splat(0.25);
            let vwy0 = f32x4_splat(wy0);
            let vwy1 = f32x4_splat(wy1);
            let r0p = r0.as_ptr();
            let r1p = r1.as_ptr();
            let op = o_row.as_mut_ptr();
            while x + 4 <= last_pair {
                unsafe {
                    let a0 = v128_load(r0p.add(x) as *const _);
                    let b0 = v128_load(r0p.add(x + 1) as *const _);
                    let a1 = v128_load(r1p.add(x) as *const _);
                    let b1 = v128_load(r1p.add(x + 1) as *const _);
                    let top_odd = f32x4_add(f32x4_mul(a0, v75), f32x4_mul(b0, v25));
                    let bot_odd = f32x4_add(f32x4_mul(a1, v75), f32x4_mul(b1, v25));
                    let odd = f32x4_add(f32x4_mul(top_odd, vwy0), f32x4_mul(bot_odd, vwy1));
                    let top_evn = f32x4_add(f32x4_mul(a0, v25), f32x4_mul(b0, v75));
                    let bot_evn = f32x4_add(f32x4_mul(a1, v25), f32x4_mul(b1, v75));
                    let evn = f32x4_add(f32x4_mul(top_evn, vwy0), f32x4_mul(bot_evn, vwy1));
                    let lo = i32x4_shuffle::<0, 4, 1, 5>(odd, evn);
                    let hi = i32x4_shuffle::<2, 6, 3, 7>(odd, evn);
                    v128_store(op.add(x * 2 + 1) as *mut _, lo);
                    v128_store(op.add(x * 2 + 5) as *mut _, hi);
                }
                x += 4;
            }
        }
        while x < last_pair {
            let a0 = r0[x];
            let b0 = r0[x + 1];
            let a1 = r1[x];
            let b1 = r1[x + 1];
            let top_odd = a0 * 0.75 + b0 * 0.25;
            let bot_odd = a1 * 0.75 + b1 * 0.25;
            o_row[x * 2 + 1] = top_odd * wy0 + bot_odd * wy1;
            let top_evn = a0 * 0.25 + b0 * 0.75;
            let bot_evn = a1 * 0.25 + b1 * 0.75;
            o_row[x * 2 + 2] = top_evn * wy0 + bot_evn * wy1;
            x += 1;
        }
        let top_last = r0[w - 1] * 1.0 + r0[w - 1] * 0.0;
        let bot_last = r1[w - 1] * 1.0 + r1[w - 1] * 0.0;
        o_row[ow - 1] = top_last * wy0 + bot_last * wy1;
    };
    for ch in 0..c {
        let src = &input[ch * in_plane..(ch + 1) * in_plane];
        let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
        let y1_0 = 1usize.min(h - 1);
        upsample_row(
            &mut dst[0..ow],
            &src[0..w],
            &src[y1_0 * w..(y1_0 + 1) * w],
            1.0,
            0.0,
        );
        for y in 0..h - 1 {
            let r0 = &src[y * w..(y + 1) * w];
            let r1 = &src[(y + 1) * w..(y + 2) * w];
            upsample_row(
                &mut dst[(y * 2 + 1) * ow..(y * 2 + 2) * ow],
                r0,
                r1,
                0.75,
                0.25,
            );
            upsample_row(
                &mut dst[(y * 2 + 2) * ow..(y * 2 + 3) * ow],
                r0,
                r1,
                0.25,
                0.75,
            );
        }
        let r_last = &src[(h - 1) * w..h * w];
        upsample_row(&mut dst[(oh - 1) * ow..oh * ow], r_last, r_last, 1.0, 0.0);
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

/// Bilinear resize into a `[3, dst_h, dst_w]` CHW buffer (`R = G = B in [0, 1]`)
/// from a grayscale pixel sampler. Computes single-channel bilinear interpolation
/// once per pixel and replicates to all 3 channels, matching [`resize_rgb_3ch`]
/// with `[v, v, v]` bit-for-bit.
pub fn resize_gray_3ch(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    mut sample_gray: impl FnMut(usize, usize) -> u8,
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
        }
    }
    buf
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
        let p_zero_bias = ConvParams::new(
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0],
            vec![0.0],
            1,
            1,
            3,
        );
        let p_one_bias = ConvParams::new(
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0],
            vec![1.0],
            1,
            1,
            3,
        );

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
        let p = ConvParams::new(weights, biases, c_out, 1, 3);
        let actual = dw_conv2d_3x3_s1_relu(&input, h, w, &p);
        let expected = reference_dw_conv2d_3x3_s1_relu(&input, h, w, &p);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 3: `conv2d_1x1` (`conv1x1_8oc_8px`, `conv1x1_4oc_16px`/`8px`, `add_1x1_4oc`, `relu_slice`)
    // with and without ReLU, 8-oc + 4-oc + 1-oc remainders, and spatial tails.
    for &(h, w, relu) in &[
        (3, 7, false),
        (3, 7, true),
        (1, 13, true),
        (2, 6, true),
        (1, 3, true),
    ] {
        case_id += 1;
        let c_in = 4;
        let c_out = 13;
        let mut input: Vec<f32> = (0..c_in * h * w).map(|i| pattern(i + w)).collect();
        for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
            if i < input.len() {
                input[i] = v;
            }
        }
        let weights: Vec<f32> = (0..c_out * c_in).map(|i| pattern(i * 5 + 2)).collect();
        let biases = vec![
            1.0, -0.0, -0.25, 0.0, -1.5, 0.5, -0.125, 0.0, 1.0, -0.0, -0.25, 0.0, -1.5,
        ];
        let p = ConvParams::new(weights, biases, c_out, c_in, 1);
        let actual = conv2d_1x1(&input, h, w, &p, relu);
        let expected = reference_conv2d_1x1(&input, h, w, &p, relu);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 4: `conv2d_3x3_s1_relu` (direct `< 8` path using `add_3tap_row_1oc`
    // and `>= 8` path using `gemm_8x8` + `gemm_4x8` + `gemm_1x8`).
    for &(h, w) in &[(3, 6), (4, 7), (4, 8), (5, 11), (3, 13), (3, 19)] {
        case_id += 1;
        let c_in = 2;
        let c_out = 13;
        let mut input: Vec<f32> = (0..c_in * h * w).map(|i| pattern(i + w * 2)).collect();
        for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
            if i < input.len() {
                input[i] = v;
            }
        }
        let weights: Vec<f32> = (0..c_out * c_in * 9).map(|i| pattern(i * 7 + 1)).collect();
        let biases = vec![
            1.0, -0.0, -0.75, 0.125, -2.0, 0.25, -0.5, 0.0, 1.0, -0.0, -0.75, 0.125, -2.0,
        ];
        let p = ConvParams::new(weights, biases, c_out, c_in, 3);
        let actual = conv2d_3x3_s1_relu(&input, h, w, &p);
        let expected = reference_conv2d_3x3_s1_relu(&input, h, w, &p);
        check_f32_bits(case_id, &actual, &expected)?;
    }

    // Case 5: `conv2d_3x3_s2_relu` (`ow < 8` scalar + `relu_slice` and `ow >= 8`
    // `gemm_8x8` + `gemm_4x8` + `gemm_1x8` paths).
    for &(h, w) in &[(6, 10), (6, 16), (6, 22), (6, 36)] {
        case_id += 1;
        let c_in = 2;
        let c_out = 13;
        let mut input: Vec<f32> = (0..c_in * h * w).map(|i| pattern(i + h)).collect();
        for (i, &v) in ADVERSARIAL_ROW.iter().enumerate() {
            if i < input.len() {
                input[i] = v;
            }
        }
        let weights: Vec<f32> = (0..c_out * c_in * 9).map(|i| pattern(i * 5 + 3)).collect();
        let biases = vec![
            1.0, -0.0, -0.5, 0.25, -1.0, 0.5, -0.25, 0.0, 1.0, -0.0, -0.5, 0.25, -1.0,
        ];
        let p = ConvParams::new(weights, biases, c_out, c_in, 3);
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
        &ConvParams::new(vec![0.0; 9], vec![-0.0], 1, 1, 3),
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
            let params = ConvParams::new(
                deterministic_vec(c_out * c_in * 9, 0x200 + idx as u64),
                deterministic_vec(c_out, 0x300 + idx as u64),
                c_out,
                c_in,
                3,
            );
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
            let params = ConvParams::new(
                deterministic_vec(c_out * c_in * 9, 0x500 + idx as u64),
                deterministic_vec(c_out, 0x600 + idx as u64),
                c_out,
                c_in,
                3,
            );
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
            let p = ConvParams::new(
                det_f32_vec(c_out * c_in * 9, seed + 1),
                det_f32_vec(c_out, seed + 2),
                c_out,
                c_in,
                3,
            );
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
            let p = ConvParams::new(
                det_f32_vec(c_out * c_in * 9, seed + 1),
                det_f32_vec(c_out, seed + 2),
                c_out,
                c_in,
                3,
            );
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
            let p = ConvParams::new(
                det_f32_vec(c_out * c_in, seed + 1),
                det_f32_vec(c_out, seed + 2),
                c_out,
                c_in,
                1,
            );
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
        let p_neg_zero = ConvParams::new(vec![0.0; 9 * 4], vec![-0.0; 9], 9, 4, 1);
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
            up: ConvParams::new(
                det_f32_vec(c_up * c_low, 403),
                det_f32_vec(c_up, 404),
                c_up,
                c_low,
                1,
            ),
            conv: ConvParams::new(
                det_f32_vec(c_up * (c_up + c_skip) * 9, 405),
                det_f32_vec(c_up, 406),
                c_up,
                c_up + c_skip,
                3,
            ),
            ds: DsBlockParams {
                dw: ConvParams::new(
                    det_f32_vec(c_up * 9, 407),
                    det_f32_vec(c_up, 408),
                    c_up,
                    1,
                    3,
                ),
                pw: ConvParams::new(
                    det_f32_vec(c_up * c_up, 409),
                    det_f32_vec(c_up, 410),
                    c_up,
                    c_up,
                    1,
                ),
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
