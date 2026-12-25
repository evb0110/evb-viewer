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
use evb_ml::{
    conv1d_k1, conv1d_k5_relu, conv2d_1x1, conv2d_3x3_s1_relu, conv2d_3x3_s2_relu, dec_stage,
    ds_seq, linear, maxpool2d_2x2, sigmoid, ConvParams, DecStageParams, DsBlockParams,
    EvbNetArchive, LetterboxSpec,
};
use scan_primitives::{BinaryImage, ComponentMap, GrayImage};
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
    spread: SpreadFeatures,
}

/// What the gutter and spread heads read. Only a landscape sheet the classical
/// split kept whole can become a spread, so the heads run when one asks.
struct SpreadFeatures {
    /// Column features of the finest decoder stage, `[c, 128]`.
    columns: Vec<f32>,
    /// Mean of each bottleneck channel.
    bottleneck: Vec<f32>,
    width: usize,
    lb: LetterboxSpec,
}

pub(crate) struct SpreadPerception {
    /// Unletterboxed 1D column gutter probabilities (length `width`, in `[0, 1]`).
    pub gutter_profile: Vec<f32>,
    /// Spread probability in `[0, 1]`.
    pub is_spread_prob: f32,
}

impl PagePerception {
    pub(crate) fn spread(&self) -> SpreadPerception {
        let SpreadFeatures {
            columns,
            bottleneck,
            width,
            lb,
        } = &self.spread;
        let (gutter_128, is_spread_prob) = net().spread_heads(columns, bottleneck);
        let sx_scale = lb.nw as f32 / *width as f32;
        let gutter_profile = (0..*width)
            .map(|x| {
                let gx = (lb.x0 as f32 + (x as f32 + 0.5) * sx_scale) * 0.25;
                sample_linear_128(&gutter_128, gx)
            })
            .collect();
        SpreadPerception {
            gutter_profile,
            is_spread_prob,
        }
    }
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
            sheet_head: archive.take_conv("sheet_head"),
            tone_head0: archive.take_conv("tone_head.0"),
            tone_head1: archive.take_conv("tone_head.1"),
            gutter0: archive.take_conv("gutter_head.0"),
            gutter1: archive.take_conv("gutter_head.1"),
            gutter2: archive.take_conv("gutter_head.2"),
            spread0: archive.take_conv("spread_fc.0"),
            spread1: archive.take_conv("spread_fc.1"),
        }
    }

    /// Run raw forward pass on `[4, 512, 512]` CHW float32 tensor.
    /// Returns `(sheet_prob_128, tone_prob_128, columns, bottleneck)`; the last
    /// two are what `spread_heads` reads.
    fn forward(&self, input: &[f32]) -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>) {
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

        // Column features of heads 3 and 4 [c, 128]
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

        let c_b = self.bottleneck[1].pw.c_out;
        let bottleneck = (0..c_b)
            .map(|c| {
                let plane = &b[c * 256..(c + 1) * 256];
                let sum: f32 = plane.iter().copied().sum();
                sum * (1.0 / 256.0)
            })
            .collect();

        (sheet, tone, col_feat, bottleneck)
    }

    /// Returns `(gutter_prob_128, is_spread_prob)`.
    fn spread_heads(&self, columns: &[f32], bottleneck: &[f32]) -> (Vec<f32>, f32) {
        // Head 3: 1D column gutter heatmap [128]
        let g0 = conv1d_k5_relu(columns, 128, &self.gutter0);
        let g1 = conv1d_k5_relu(&g0, 128, &self.gutter1);
        let mut gutter = conv1d_k1(&g1, 128, &self.gutter2);
        for v in &mut gutter {
            *v = sigmoid(*v);
        }

        // Head 4: spread classifier
        let mut fc_in = bottleneck.to_vec();
        fc_in.extend(
            columns
                .chunks_exact(128)
                .map(|row| row.iter().copied().fold(f32::NEG_INFINITY, f32::max)),
        );
        let h0 = linear(&fc_in, &self.spread0, true);
        let sp = linear(&h0, &self.spread1, false);
        (gutter, sigmoid(sp[0]))
    }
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

/// Fast word-packed bilinear unletterboxing of a `128x128` probability grid into a `(w, h)` mask.
fn unletterbox_mask_128(
    grid: &[f32],
    w: usize,
    h: usize,
    lb: LetterboxSpec,
    threshold: f32,
) -> BinaryImage {
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let mut any_above = false;
    let mut any_below = false;
    for &v in grid {
        if v >= threshold {
            any_above = true;
        } else {
            any_below = true;
        }
        if any_above && any_below {
            break;
        }
    }
    if !any_above {
        return BinaryImage::new(w, h);
    }
    if !any_below {
        return BinaryImage::new(w, h).invert();
    }
    let sx_scale = lb.nw as f32 / w as f32;
    let sy_scale = lb.nh as f32 / h as f32;
    let mut x0_lut = Vec::with_capacity(w);
    let mut x1_lut = Vec::with_capacity(w);
    let mut wx_lut = Vec::with_capacity(w);
    for x in 0..w {
        let gx = (lb.x0 as f32 + (x as f32 + 0.5) * sx_scale) * 0.25;
        let sx = (gx - 0.5).clamp(0.0, 127.0);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(127);
        x0_lut.push(x0);
        x1_lut.push(x1);
        wx_lut.push(sx - x0 as f32);
    }
    BinaryImage::from_row_words(w, h, |y, dst_row| {
        let gy = (lb.y0 as f32 + (y as f32 + 0.5) * sy_scale) * 0.25;
        let sy = (gy - 0.5).clamp(0.0, 127.0);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(127);
        let wy = sy - y0 as f32;
        let wy0 = 1.0 - wy;
        let r0 = &grid[y0 * 128..(y0 + 1) * 128];
        let r1 = &grid[y1 * 128..(y1 + 1) * 128];
        // Blend the two 128-wide rows once per output row (128 FMAs instead of 4 * w!).
        let mut blended = [0.0f32; 128];
        for c in 0..128 {
            blended[c] = r0[c] * wy0 + r1[c] * wy;
        }
        // Interpolation between two columns stays within their values, give or
        // take rounding, so a row that stays below the threshold is empty.
        if blended.iter().copied().fold(f32::NEG_INFINITY, f32::max) < threshold - 1e-3 {
            return;
        }
        let full_words = w / 32;
        for (wx_i, target) in dst_row.iter_mut().enumerate().take(full_words) {
            let base = wx_i * 32;
            let mut word = 0u32;
            for bit in 0..32 {
                let x = base + bit;
                let v0 = blended[x0_lut[x]];
                let v1 = blended[x1_lut[x]];
                let val = v0 + (v1 - v0) * wx_lut[x];
                word |= u32::from(val >= threshold) << (31 - bit);
            }
            *target = word;
        }
        let rem_base = full_words * 32;
        if rem_base < w {
            let mut word = 0u32;
            for bit in 0..(w - rem_base) {
                let x = rem_base + bit;
                let v0 = blended[x0_lut[x]];
                let v1 = blended[x1_lut[x]];
                let val = v0 + (v1 - v0) * wx_lut[x];
                word |= u32::from(val >= threshold) << (31 - bit);
            }
            dst_row[full_words] = word;
        }
    })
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
    let empty = BinaryImage::new(w, h);
    if w < 32 || h < 32 {
        return empty;
    }
    // Fast exit: if no pixel on the 4 image borders is >= 253, no edge component can exist.
    let top_row = gray.row(0);
    let bot_row = gray.row(h - 1);
    let has_border_white = top_row.iter().any(|&v| v >= 253)
        || bot_row.iter().any(|&v| v >= 253)
        || (1..h - 1).any(|y| {
            let row = gray.row(y);
            row[0] >= 253 || row[w - 1] >= 253
        });
    if !has_border_white {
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

    let cand = BinaryImage::from_row_words(w, h, |y, out_row| {
        let row = gray.row(y);
        let full_words = w / 32;
        for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
            let base = wi * 32;
            let mut word = 0u32;
            for bit in 0..32 {
                word |= u32::from(row[base + bit] >= 253) << (31 - bit);
            }
            *target = word;
        }
        let rem_base = full_words * 32;
        if rem_base < w {
            let mut word = 0u32;
            for bit in 0..(w - rem_base) {
                word |= u32::from(row[rem_base + bit] >= 253) << (31 - bit);
            }
            out_row[full_words] = word;
        }
    });
    let comps = ComponentMap::from_binary(&cand);
    let num_labels = comps.components().len() + 1;
    let mut is_edge = vec![false; num_labels];
    for x in 0..w {
        is_edge[comps.label_at(x, 0) as usize] = true;
        is_edge[comps.label_at(x, h - 1) as usize] = true;
    }
    for y in 0..h {
        is_edge[comps.label_at(0, y) as usize] = true;
        is_edge[comps.label_at(w - 1, y) as usize] = true;
    }
    is_edge[0] = false;
    if !is_edge.iter().any(|&v| v) {
        return empty;
    }

    // Validate flatness (>= 80% pixels >= 254) and sharp boundary drop (>= 10 levels
    // immediately outside the component) per edge-connected component so a valid white
    // strip on one side cannot smuggle a smooth scanner overexposure highlight elsewhere.
    let flat254_mask = BinaryImage::from_row_words(w, h, |y, out_row| {
        let row = gray.row(y);
        let full_words = w / 32;
        for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
            let base = wi * 32;
            let mut word = 0u32;
            for bit in 0..32 {
                word |= u32::from(row[base + bit] >= 254) << (31 - bit);
            }
            *target = word;
        }
        let rem_base = full_words * 32;
        if rem_base < w {
            let mut word = 0u32;
            for bit in 0..(w - rem_base) {
                word |= u32::from(row[rem_base + bit] >= 254) << (31 - bit);
            }
            out_row[full_words] = word;
        }
    });
    let comp_flat254 = comps.mask_counts_by_component(&flat254_mask);

    let mut valid_comp = vec![false; num_labels];
    for comp in comps.components() {
        let lab = comp.label as usize;
        if !is_edge[lab] || comp.area == 0 || comp_flat254[lab] * 100 < comp.area * 80 {
            continue;
        }
        // Check median intensity in the 2px exterior ring around this component,
        // scoped strictly to its padded bounding box.
        let x0 = comp.left.saturating_sub(2);
        let y0 = comp.top.saturating_sub(2);
        let x1 = (comp.right + 2).min(w - 1);
        let y1 = (comp.bottom + 2).min(h - 1);
        let sub_w = x1 - x0 + 1;
        let sub_h = y1 - y0 + 1;
        let sub_comp = BinaryImage::from_fn_parallel(sub_w, sub_h, |sx, sy| {
            comps.label_at(x0 + sx, y0 + sy) == comp.label
        });
        let border_band = scan_primitives::morphology::dilate(&sub_comp, 2, 2).subtract(&sub_comp);
        let mut band_hist = [0u32; 256];
        let mut band_count = 0u64;
        for sy in 0..sub_h {
            let row = gray.row(y0 + sy);
            for sx in 0..sub_w {
                if border_band.get(sx, sy) {
                    band_hist[usize::from(row[x0 + sx])] += 1;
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

    let white_count: usize = comps
        .components()
        .iter()
        .filter(|c| valid_comp[c.label as usize])
        .map(|c| c.area)
        .sum();
    if white_count == 0 || white_count * 100 > w * h * 45 {
        return empty;
    }
    comps.retain(|c| valid_comp[c.label as usize])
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
    let (sheet_128, tone_128, columns, bottleneck) = net().forward(&input);

    let white_canvas = detect_white_canvas_border(gray);

    // Slightly dilate outside_mask by 3px into non-edge transitions so the 255->233 canvas step
    // or dark scanner fringe never contaminates background or binarization.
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
    } else if !may_have_dark_bed(gray, color) {
        BinaryImage::new(w, h)
    } else {
        let base_outside = outside_main_sheet(&sheet_128, w, h, lb);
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
        let physical_dark = BinaryImage::from_fn_parallel(w, h, |x, y| {
            if !base_outside.get(x, y) || gray.get(x, y) > dark_bed_ceiling {
                return false;
            }
            if let Some(rgb) = color.filter(|rgb| rgb.width() == w && rgb.height() == h) {
                let [r, g, b] = rgb.get(x, y);
                if r.max(g).max(b) - r.min(g).min(b) > 28 {
                    return false;
                }
            }
            true
        });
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
        let refined_cnt: u64 = p_comps
            .components()
            .iter()
            .filter(|c| edge_dark[c.label as usize])
            .map(|c| c.area as u64)
            .sum();
        if (refined_cnt * 1000) >= ((w * h) as u64) * 45 {
            p_comps.retain(|c| edge_dark[c.label as usize])
        } else {
            BinaryImage::new(w, h)
        }
    };

    let outside_mask = finalize_outside_mask(gray, verified_outside, has_white_canvas);
    let final_sheet = outside_mask.invert();

    // Unletterbox tone mask
    let tone_mask = unletterbox_mask_128(&tone_128, w, h, lb, 0.45).and(&final_sheet);

    Some(PagePerception {
        sheet_mask: final_sheet,
        outside_mask,
        tone_mask,
        spread: SpreadFeatures {
            columns,
            bottleneck,
            width: w,
            lb,
        },
    })
}

/// Exact `outside_mask`-only perception path when neither `tone_mask` nor spread
/// promotion is needed. Produces the exact same `outside_mask` as
/// `run_page_perception`, bypassing the 512px CNN whenever a white canvas
/// border is present or no border-connected dark achromatic bed can reach the
/// 4.5% area floor.
pub(crate) fn run_page_perception_outside_only(
    gray: &GrayImage,
    color: Option<&RgbImage>,
) -> Option<BinaryImage> {
    let (w, h) = (gray.width(), gray.height());
    if w.min(h) < MIN_PERCEPTION_DIM {
        return None;
    }
    let white_canvas = detect_white_canvas_border(gray);
    if white_canvas.count_black() > 0 {
        return Some(finalize_outside_mask(gray, white_canvas, true));
    }
    if !may_have_dark_bed(gray, color) {
        return None;
    }
    run_page_perception(gray, color).map(|p| p.outside_mask)
}

/// Whether a dark scanner bed can reach the area floor of `outside_mask`,
/// decided from the page's own pixels, without the network's sheet mask.
fn may_have_dark_bed(gray: &GrayImage, color: Option<&RgbImage>) -> bool {
    let (w, h) = (gray.width(), gray.height());
    // Any non-white-canvas `outside_mask` is a subset of border-connected
    // achromatic pixels with `gray <= dark_bed_ceiling <= 110` covering >= 4.5%
    // of the page. Verify that necessary condition before invoking the CNN.
    let total_pixels = (w as u64) * (h as u64);
    let min_pixels = (total_pixels * 45).div_ceil(1000);
    let rgb_opt = color.filter(|rgb| rgb.width() == w && rgb.height() == h);
    let mut dark_count = 0u64;
    let mut has_border_dark = false;
    for y in 0..h {
        let row = gray.row(y);
        let on_y_border = y == 0 || y + 1 == h;
        for (x, &g) in row.iter().enumerate() {
            if g <= 110 {
                if let Some(rgb) = rgb_opt {
                    let [r, gg, b] = rgb.get(x, y);
                    if r.max(gg).max(b) - r.min(gg).min(b) > 28 {
                        continue;
                    }
                }
                dark_count += 1;
                if on_y_border || x == 0 || x + 1 == w {
                    has_border_dark = true;
                }
            }
        }
    }
    if !has_border_dark || dark_count < min_pixels {
        return false;
    }
    let possible_dark = BinaryImage::from_fn_parallel(w, h, |x, y| {
        if gray.get(x, y) > 110 {
            return false;
        }
        if let Some(rgb) = rgb_opt {
            let [r, gg, b] = rgb.get(x, y);
            if r.max(gg).max(b) - r.min(gg).min(b) > 28 {
                return false;
            }
        }
        true
    });
    let p_comps = ComponentMap::from_binary(&possible_dark);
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
    let border_dark_cnt: u64 = p_comps
        .components()
        .iter()
        .filter(|c| edge_dark[c.label as usize])
        .map(|c| c.area as u64)
        .sum();
    (border_dark_cnt * 1000) >= total_pixels * 45
}

/// Pixels outside the main sheet of the network's `[128, 128]` sheet map.
fn outside_main_sheet(sheet_128: &[f32], w: usize, h: usize, lb: LetterboxSpec) -> BinaryImage {
    let raw_sheet = unletterbox_mask_128(sheet_128, w, h, lb, 0.45);
    // Fast path: when every pixel is inside the sheet, no connected-component pass is needed.
    if raw_sheet.count_black() == w.saturating_mul(h) {
        return BinaryImage::new(w, h);
    }
    // Keep the largest connected sheet component if it covers >= 20% of the image.
    let comps = ComponentMap::from_binary(&raw_sheet);
    let best = comps.components().iter().max_by_key(|c| c.area);
    let Some(main_comp) = best.filter(|c| c.area * 5 >= w * h) else {
        // Fallback: the entire page is sheet.
        return BinaryImage::new(w, h);
    };
    let main_only = comps.retain(|c| c.label == main_comp.label);
    // Only border-connected inverted regions are outside_sheet (never punch interior holes!)
    let inv_comps = ComponentMap::from_binary(&main_only.invert());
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
    inv_comps.retain(|c| edge_out[c.label as usize])
}

fn finalize_outside_mask(
    gray: &GrayImage,
    verified_outside: BinaryImage,
    has_white_canvas: bool,
) -> BinaryImage {
    let (w, h) = (gray.width(), gray.height());
    if verified_outside.count_black() == 0 {
        return verified_outside;
    }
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
        let spread = p.spread();
        assert!(
            spread.is_spread_prob > 0.5,
            "expected spread prob > 0.5, got {}",
            spread.is_spread_prob
        );
        let peak_x = spread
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
        let (sheet, tone, columns, bottleneck) = net().forward(&inp);
        let (gutter, spread) = net().spread_heads(&columns, &bottleneck);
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

    #[test]
    fn white_canvas_border_validates_multiple_edge_touching_fragments_independently() {
        let (w, h) = (320, 240);
        let mut img = GrayImage::new(w, h, 226);
        // Fragment 1 (top-left border): flat 255 PDF canvas strip with sharp 29-level drop.
        for y in 0..16 {
            for x in 0..80 {
                img.set(x, y, 255);
            }
        }
        // Fragment 2 (bottom-right border): flat 255 PDF canvas strip with sharp drop.
        for y in (h - 18)..h {
            for x in (w - 90)..w {
                img.set(x, y, 255);
            }
        }
        // Fragment 3 (right-middle border): gradual scanner highlight surrounded by 249 halo
        // (drop < 10 levels), which must be rejected while Fragments 1 & 2 stay accepted.
        for y in 90..130 {
            for x in (w - 24)..w {
                img.set(x, y, 249);
            }
        }
        for y in 94..126 {
            for x in (w - 18)..w {
                img.set(x, y, 255);
            }
        }
        // Fragment 4 (left-middle border): dim 253 strip (< 80% >= 254), must be rejected.
        for y in 100..120 {
            for x in 0..20 {
                img.set(x, y, 253);
            }
        }

        let wc = detect_white_canvas_border(&img);
        assert!(wc.get(10, 4), "top-left flat 255 strip must be accepted");
        assert!(
            wc.get(w - 10, h - 4),
            "bottom-right flat 255 strip must be accepted"
        );
        assert!(
            !wc.get(w - 6, 110),
            "gradual highlight without sharp exterior drop must be rejected"
        );
        assert!(!wc.get(4, 110), "non-flat 253 edge strip must be rejected");
        assert!(
            !wc.get(w / 2, h / 2),
            "interior paper must never be marked as white canvas"
        );
        assert_eq!(wc.count_black(), 16 * 80 + 18 * 90);
    }
}
