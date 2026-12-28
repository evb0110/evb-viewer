use crate::{DjVuPage, Error, Result};
use djvu_rs::{
    djvu_render::{RenderOptions as NativeOptions, RenderRequest},
    Pixmap, Rotation,
};
use scan_primitives::{GrayImage, RgbImage};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Default, Debug, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Color,
    Mask,
    Black,
    Background,
    Foreground,
}
#[derive(Default, Debug, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    #[default]
    Rgb,
    Rgba,
    Pbm,
}
#[derive(Debug, Deserialize, Clone, Copy)]
pub struct Rectangle {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RenderOptions {
    pub mode: Mode,
    pub pixel_format: PixelFormat,
    pub target_width: Option<usize>,
    pub target_height: Option<usize>,
    pub rect: Option<Rectangle>,
}
pub struct Raster {
    pub width: usize,
    pub height: usize,
    pub bytes: Vec<u8>,
}

pub fn dimensions(page: &DjVuPage) -> (usize, usize, u16) {
    let (w, h) = (page.width() as usize, page.height() as usize);
    match page.rotation() {
        Rotation::None => (w, h, 0),
        Rotation::Ccw90 => (h, w, 90),
        Rotation::Rot180 => (w, h, 180),
        Rotation::Cw90 => (h, w, 270),
    }
}
fn image(w: usize, h: usize, data: Vec<u8>) -> Result<RgbImage> {
    RgbImage::from_vec(w, h, data).ok_or(Error::Invalid("Invalid DjVu image size"))
}
fn rgb(pixmap: Pixmap) -> Result<RgbImage> {
    let mut data = pixmap.data;
    let n = data.len() / 4;
    for i in 0..n {
        data.copy_within(i * 4..i * 4 + 3, i * 3);
    }
    data.truncate(n * 3);
    image(pixmap.width as usize, pixmap.height as usize, data)
}
pub(crate) fn mask_bytes(page: &DjVuPage) -> Option<usize> {
    page.raw_chunk(b"Sjbz")
        .or_else(|| page.raw_chunk(b"Smmr"))
        .map(<[u8]>::len)
}
fn validate_jpeg_chunk(bytes: &[u8]) -> Result<(usize, usize)> {
    use zune_jpeg::{zune_core::bytestream::ZCursor, JpegDecoder};
    let mut decoder = JpegDecoder::new(ZCursor::new(bytes));
    decoder
        .decode_headers()
        .map_err(|_| Error::Invalid("Invalid DjVu JPEG header"))?;
    let info = decoder
        .info()
        .ok_or(Error::Invalid("Missing DjVu JPEG dimensions"))?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|p| p > Pixmap::MAX_PIXELS) {
        return Err(Error::Invalid("DjVu JPEG dimensions exceed limit"));
    }
    Ok((w, h))
}
pub(crate) fn jpeg_layer(bytes: &[u8]) -> Result<RgbImage> {
    use zune_jpeg::{
        zune_core::{bytestream::ZCursor, options::DecoderOptions},
        JpegDecoder,
    };
    let (w, h) = validate_jpeg_chunk(bytes)?;
    let options = DecoderOptions::default().set_max_width(w).set_max_height(h);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let data = decoder
        .decode()
        .map_err(|_| Error::Invalid("Invalid DjVu JPEG layer"))?;
    image(w, h, data)
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<()> {
    if cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn upright_layer(
    layer: RgbImage,
    rotation: Rotation,
    cancelled: &dyn Fn() -> bool,
) -> Result<RgbImage> {
    let (w, h) = (layer.width(), layer.height());
    let mut output = match rotation {
        Rotation::None => return Ok(layer),
        Rotation::Ccw90 | Rotation::Cw90 => RgbImage::new(h, w, [0; 3]),
        Rotation::Rot180 => RgbImage::new(w, h, [0; 3]),
    };
    for y in 0..h {
        if (y & 63) == 0 {
            check_cancelled(cancelled)?;
        }
        for x in 0..w {
            let (u, v) = match rotation {
                Rotation::Ccw90 => (y, w - 1 - x),
                Rotation::Cw90 => (h - 1 - y, x),
                Rotation::Rot180 => (w - 1 - x, h - 1 - y),
                Rotation::None => (x, y),
            };
            output.set(u, v, layer.get(x, y));
        }
    }
    Ok(output)
}

fn native(page: &DjVuPage, mode: Mode, cancelled: &dyn Fn() -> bool) -> Result<Option<RgbImage>> {
    check_cancelled(cancelled)?;
    let (w, h, rotation) = dimensions(page);
    let has_mask = mask_bytes(page).is_some();
    if mode == Mode::Mask || mode == Mode::Black && has_mask {
        let Some(mask) = page.extract_mask()? else {
            return Ok(None);
        };
        check_cancelled(cancelled)?;
        let mut out = RgbImage::new(w, h, [255; 3]);
        for y in 0..mask.height as usize {
            if (y & 63) == 0 {
                check_cancelled(cancelled)?;
            }
            for x in 0..mask.width as usize {
                if !mask.get(x as u32, y as u32) {
                    continue;
                }
                let (x, y) = match rotation {
                    90 => (y, h.saturating_sub(x + 1)),
                    180 => (w.saturating_sub(x + 1), h.saturating_sub(y + 1)),
                    270 => (w.saturating_sub(y + 1), x),
                    _ => (x, y),
                };
                if x < w && y < h {
                    out.set(x, y, [0; 3]);
                }
            }
        }
        return Ok(Some(out));
    }
    // Above the upstream RGBA pixmap ceiling, decode a grayscale photograph
    // straight to Gray8. No 4-byte-per-pixel intermediate is needed.
    if w * h > Pixmap::MAX_PIXELS
        && !has_mask
        && rotation == 0
        && mode != Mode::Foreground
        && page
            .raw_chunk(b"BG44")
            .and_then(|b| b.get(2))
            .is_some_and(|b| b & 128 != 0)
    {
        let bg = page
            .decoded_bg44()
            .ok_or(Error::Invalid("Invalid large IW44 image"))?;
        check_cancelled(cancelled)?;
        let gray = bg
            .to_gray8()
            .map_err(|_| Error::Invalid("Invalid grayscale layer"))?;
        check_cancelled(cancelled)?;
        let mut bytes = Vec::with_capacity(gray.data.len() * 3);
        for (i, value) in gray.data.into_iter().enumerate() {
            if (i & 65535) == 0 {
                check_cancelled(cancelled)?;
            }
            bytes.extend_from_slice(&[value; 3]);
        }
        return image(gray.width as usize, gray.height as usize, bytes).map(Some);
    }
    if mode == Mode::Background && has_mask
        || mode == Mode::Foreground && page.raw_chunk(b"FGbz").is_none()
    {
        let (plane, jpeg) = if mode == Mode::Background {
            (page.extract_background()?, page.raw_chunk(b"BGjp"))
        } else {
            (page.extract_foreground()?, page.raw_chunk(b"FGjp"))
        };
        check_cancelled(cancelled)?;
        let layer = match plane {
            Some(pixmap) => rgb(pixmap)?,
            None => match jpeg {
                Some(bytes) => jpeg_layer(bytes)?,
                None => return Ok(None),
            },
        };
        check_cancelled(cancelled)?;
        return upright_layer(layer, page.rotation(), cancelled).map(Some);
    }
    if w.checked_mul(h).is_none_or(|p| p > Pixmap::MAX_PIXELS) {
        return Err(Error::Invalid("DjVu page dimensions exceed limit"));
    }
    if page.raw_chunk(b"BG44").is_none() {
        if let Some(bytes) = page.raw_chunk(b"BGjp") {
            validate_jpeg_chunk(bytes)?;
        }
    }
    if page.raw_chunk(b"FG44").is_none() {
        if let Some(bytes) = page.raw_chunk(b"FGjp") {
            validate_jpeg_chunk(bytes)?;
        }
    }
    check_cancelled(cancelled)?;
    let request = RenderRequest::new(NativeOptions {
        width: page.width().into(),
        height: page.height().into(),
        ..Default::default()
    });
    let mut result = rgb(request.pixmap(page)?)?;
    check_cancelled(cancelled)?;
    if mode == Mode::Foreground {
        let Some(mask) = page.extract_mask()? else {
            return Ok(None);
        };
        check_cancelled(cancelled)?;
        for (i, pixel) in result.data_mut().chunks_exact_mut(3).enumerate() {
            if (i & 65535) == 0 {
                check_cancelled(cancelled)?;
            }
            let (x, y) = (i % w, i / w);
            let (x, y) = match rotation {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                270 => (y, w - 1 - x),
                _ => (x, y),
            };
            let (x, y) = (x as u32, y as u32);
            if x >= mask.width || y >= mask.height || !mask.get(x, y) {
                pixel.fill(255);
            }
        }
    }
    Ok(Some(result))
}

fn has_color_layers(page: &DjVuPage) -> bool {
    [
        b"BG44", b"BGjp", b"BG2k", b"FG44", b"FGjp", b"FGbz", b"FG2k",
    ]
    .iter()
    .any(|id| page.raw_chunk(id).is_some())
}

fn is_grayscale_bg44(page: &DjVuPage) -> bool {
    page.raw_chunk(b"BG44")
        .and_then(|b| b.get(2))
        .is_some_and(|b| b & 128 != 0)
}

/// Exact area-coverage weights for reducing `source_len` samples to `out_len`,
/// matching `scan_primitives::RgbImage::resample_to_dimensions`.
struct AreaTaps {
    spans: Vec<(usize, usize, usize)>,
    weights: Vec<u64>,
}

impl AreaTaps {
    fn new(source_len: usize, out_len: usize) -> Self {
        let (source, out) = (source_len as u64, out_len as u64);
        let mut spans = Vec::with_capacity(out_len);
        let mut weights = Vec::with_capacity(source_len.saturating_add(out_len));
        for index in 0..out {
            let (low, high) = (index * source, (index + 1) * source);
            let (first, last) = (low / out, (high - 1) / out);
            let start = weights.len();
            for cell in first..=last {
                weights.push(((cell + 1) * out).min(high) - (cell * out).max(low));
            }
            spans.push((first as usize, start, weights.len()));
        }
        Self { spans, weights }
    }

    #[inline]
    fn get(&self, index: usize) -> (usize, &[u64]) {
        let (first, start, end) = self.spans[index];
        (first, &self.weights[start..end])
    }
}

#[inline]
fn write_rgb_pixel(out: &mut [u8], col: usize, r: u8, g: u8, b: u8, format: PixelFormat) {
    match format {
        PixelFormat::Rgb => {
            let dst = &mut out[col * 3..col * 3 + 3];
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
        }
        PixelFormat::Rgba => {
            let dst = &mut out[col * 4..col * 4 + 4];
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
            dst[3] = 255;
        }
        PixelFormat::Pbm => {
            if u16::from(r) + u16::from(g) + u16::from(b) < 384 {
                out[col / 8] |= 128 >> (col % 8);
            }
        }
    }
}

#[inline]
fn write_gray_pixel(out: &mut [u8], col: usize, gray: u8, format: PixelFormat) {
    write_rgb_pixel(out, col, gray, gray, gray, format);
}

fn build_gamma_lut(page: &DjVuPage) -> Option<[u8; 256]> {
    let gamma = page.gamma();
    if gamma > 0.0 && gamma.is_finite() {
        let exponent = gamma / 2.2;
        if (exponent - 1.0).abs() >= 1e-4 {
            let mut lut = [0u8; 256];
            for (i, slot) in lut.iter_mut().enumerate() {
                *slot = ((i as f32 / 255.0).powf(exponent) * 255.0 + 0.5) as u8;
            }
            return Some(lut);
        }
    }
    None
}

#[inline]
fn upright_to_raw(
    ux: usize,
    uy: usize,
    raw_tw: usize,
    raw_th: usize,
    rotation: u16,
) -> (usize, usize) {
    match rotation {
        90 => (raw_tw - 1 - uy, ux),
        180 => (raw_tw - 1 - ux, raw_th - 1 - uy),
        270 => (uy, raw_th - 1 - ux),
        _ => (ux, uy),
    }
}

#[allow(clippy::too_many_arguments)]
fn accumulate_mask_row(
    mask: &djvu_rs::Bitmap,
    w: usize,
    h: usize,
    rotation: u16,
    row_bytes: usize,
    min_sx: usize,
    max_sx: usize,
    first_y: usize,
    y_weights: &[u64],
    ink_cols: &mut [u32],
) -> bool {
    ink_cols[min_sx..max_sx].fill(0);
    let mut row_has_ink = false;
    for (dy, &wy_u64) in y_weights.iter().enumerate() {
        let wy = wy_u64 as u32;
        let sy = first_y + dy;
        match rotation {
            0 => {
                let src = &mask.data[sy * row_bytes..(sy + 1) * row_bytes];
                let b0 = min_sx / 8;
                let b1 = max_sx.div_ceil(8);
                for (bi, &raw_byte) in src[b0..b1].iter().enumerate() {
                    let mut byte = raw_byte;
                    if byte == 0 {
                        continue;
                    }
                    row_has_ink = true;
                    let base = (b0 + bi) * 8;
                    if byte == 0xFF && base + 8 <= w {
                        for slot in &mut ink_cols[base..base + 8] {
                            *slot += wy;
                        }
                        continue;
                    }
                    while byte != 0 {
                        let bit = byte.leading_zeros() as usize;
                        let sx = base + bit;
                        if sx < w {
                            ink_cols[sx] += wy;
                        }
                        byte &= !(0x80u8 >> bit);
                    }
                }
            }
            180 => {
                let my = h - 1 - sy;
                let src = &mask.data[my * row_bytes..(my + 1) * row_bytes];
                let m_min = w - max_sx;
                let m_max = w - min_sx;
                let b0 = m_min / 8;
                let b1 = m_max.div_ceil(8);
                for (bi, &raw_byte) in src[b0..b1].iter().enumerate() {
                    let mut byte = raw_byte;
                    if byte == 0 {
                        continue;
                    }
                    row_has_ink = true;
                    let base = (b0 + bi) * 8;
                    while byte != 0 {
                        let bit = byte.leading_zeros() as usize;
                        let mx = base + bit;
                        if mx < w {
                            ink_cols[w - 1 - mx] += wy;
                        }
                        byte &= !(0x80u8 >> bit);
                    }
                }
            }
            90 => {
                let mx = (h - 1 - sy) as u32;
                for (sx, slot) in ink_cols.iter_mut().enumerate().take(max_sx).skip(min_sx) {
                    if mask.get(mx, sx as u32) {
                        *slot += wy;
                        row_has_ink = true;
                    }
                }
            }
            270 => {
                let mx = sy as u32;
                for (sx, slot) in ink_cols.iter_mut().enumerate().take(max_sx).skip(min_sx) {
                    if mask.get(mx, (w - 1 - sx) as u32) {
                        *slot += wy;
                        row_has_ink = true;
                    }
                }
            }
            _ => {}
        }
    }
    row_has_ink
}

enum ColorPlane {
    Uniform([u8; 3]),
    GrayExact(GrayImage),
    RgbExact(RgbImage),
    GrayScaled {
        img: GrayImage,
        x_lut: Vec<(usize, usize, u32)>,
        y_lut: Vec<(usize, usize, u32)>,
    },
    RgbScaled {
        img: RgbImage,
        x_lut: Vec<(usize, usize, u32)>,
        y_lut: Vec<(usize, usize, u32)>,
    },
    RgbaScaled {
        pm: std::sync::Arc<Pixmap>,
        x_lut: Vec<(usize, usize, u32)>,
        y_lut: Vec<(usize, usize, u32)>,
    },
}

fn build_bilinear_lut(out_len: usize, src_len: usize) -> Vec<(usize, usize, u32)> {
    let mut lut = Vec::with_capacity(out_len);
    let den = (out_len * 2) as u64;
    for i in 0..out_len {
        if src_len <= 1 {
            lut.push((0, 0, 0));
            continue;
        }
        let num = ((i * 2 + 1) * src_len) as u64;
        let scaled = (num << 8) / den;
        let centered = scaled.saturating_sub(128);
        let i0 = ((centered >> 8) as usize).min(src_len - 1);
        let i1 = (i0 + 1).min(src_len - 1);
        let frac = if i0 == i1 {
            0
        } else {
            (centered & 0xFF) as u32
        };
        lut.push((i0, i1, frac));
    }
    lut
}

impl ColorPlane {
    #[inline]
    fn sample(&self, rx: usize, ry: usize) -> [u8; 3] {
        match self {
            ColorPlane::Uniform(c) => *c,
            ColorPlane::GrayExact(img) => {
                let g = img.get(rx, ry);
                [g, g, g]
            }
            ColorPlane::RgbExact(img) => img.get(rx, ry),
            ColorPlane::GrayScaled { img, x_lut, y_lut } => {
                let (x0, x1, fx) = x_lut[rx];
                let (y0, y1, fy) = y_lut[ry];
                let ifx = 256 - fx;
                let ify = 256 - fy;
                let top = u32::from(img.get(x0, y0)) * ifx + u32::from(img.get(x1, y0)) * fx;
                let bot = u32::from(img.get(x0, y1)) * ifx + u32::from(img.get(x1, y1)) * fx;
                let g = ((top * ify + bot * fy + 32768) >> 16) as u8;
                [g, g, g]
            }
            ColorPlane::RgbScaled { img, x_lut, y_lut } => {
                let (x0, x1, fx) = x_lut[rx];
                let (y0, y1, fy) = y_lut[ry];
                let ifx = 256 - fx;
                let ify = 256 - fy;
                let p00 = img.get(x0, y0);
                let p10 = img.get(x1, y0);
                let p01 = img.get(x0, y1);
                let p11 = img.get(x1, y1);
                [
                    (((u32::from(p00[0]) * ifx + u32::from(p10[0]) * fx) * ify
                        + (u32::from(p01[0]) * ifx + u32::from(p11[0]) * fx) * fy
                        + 32768)
                        >> 16) as u8,
                    (((u32::from(p00[1]) * ifx + u32::from(p10[1]) * fx) * ify
                        + (u32::from(p01[1]) * ifx + u32::from(p11[1]) * fx) * fy
                        + 32768)
                        >> 16) as u8,
                    (((u32::from(p00[2]) * ifx + u32::from(p10[2]) * fx) * ify
                        + (u32::from(p01[2]) * ifx + u32::from(p11[2]) * fx) * fy
                        + 32768)
                        >> 16) as u8,
                ]
            }
            ColorPlane::RgbaScaled { pm, x_lut, y_lut } => {
                let (x0, x1, fx) = x_lut[rx];
                let (y0, y1, fy) = y_lut[ry];
                let ifx = 256 - fx;
                let ify = 256 - fy;
                let stride = pm.width as usize * 4;
                let r0 = &pm.data[y0 * stride..];
                let r1 = &pm.data[y1 * stride..];
                let o0 = x0 * 4;
                let o1 = x1 * 4;
                [
                    (((u32::from(r0[o0]) * ifx + u32::from(r0[o1]) * fx) * ify
                        + (u32::from(r1[o0]) * ifx + u32::from(r1[o1]) * fx) * fy
                        + 32768)
                        >> 16) as u8,
                    (((u32::from(r0[o0 + 1]) * ifx + u32::from(r0[o1 + 1]) * fx) * ify
                        + (u32::from(r1[o0 + 1]) * ifx + u32::from(r1[o1 + 1]) * fx) * fy
                        + 32768)
                        >> 16) as u8,
                    (((u32::from(r0[o0 + 2]) * ifx + u32::from(r0[o1 + 2]) * fx) * ify
                        + (u32::from(r1[o0 + 2]) * ifx + u32::from(r1[o1 + 2]) * fx) * fy
                        + 32768)
                        >> 16) as u8,
                ]
            }
        }
    }
}

fn iw44_reduction_is_legal(page_w: usize, page_h: usize, plane_w: usize, plane_h: usize) -> bool {
    if page_w == 0 || page_h == 0 || plane_w == 0 || plane_h == 0 {
        return false;
    }
    (1..=12usize).any(|red| page_w.div_ceil(red) == plane_w && page_h.div_ceil(red) == plane_h)
}

fn bg44_header_dims(page: &DjVuPage) -> Option<(usize, usize)> {
    let header = page.raw_chunk(b"BG44")?.get(4..8)?;
    let w = u16::from_be_bytes([header[0], header[1]]) as usize;
    let h = u16::from_be_bytes([header[2], header[3]]) as usize;
    (w > 0 && h > 0).then_some((w, h))
}

fn decode_bg_plane(
    page: &DjVuPage,
    raw_tw: usize,
    raw_th: usize,
    allow_relaxed_bg_subsample: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<ColorPlane>> {
    check_cancelled(cancelled)?;
    if page.raw_chunk(b"BG44").is_some() {
        let Some((bg_w, bg_h)) = bg44_header_dims(page) else {
            return Ok(None);
        };
        if !iw44_reduction_is_legal(page.width() as usize, page.height() as usize, bg_w, bg_h) {
            return Ok(None);
        }
        let sub = [8usize, 4, 2, 1]
            .into_iter()
            .find(|&s| {
                let sw = bg_w.div_ceil(s);
                let sh = bg_h.div_ceil(s);
                if allow_relaxed_bg_subsample {
                    sw * 3 >= raw_tw * 2 && sh * 3 >= raw_th * 2
                } else {
                    sw >= raw_tw && sh >= raw_th
                }
            })
            .unwrap_or(1);
        let bg_ref = if sub >= 4 {
            page.decoded_bg44_partial()
                .or_else(|| page.decoded_bg44())
                .ok_or(Error::Invalid("Invalid DjVu IW44 image"))?
        } else {
            page.decoded_bg44()
                .ok_or(Error::Invalid("Invalid DjVu IW44 image"))?
        };
        check_cancelled(cancelled)?;
        if is_grayscale_bg44(page) {
            let gray = bg_ref
                .to_gray8_subsample(sub as u32)
                .map_err(|_| Error::Invalid("Invalid grayscale layer"))?;
            check_cancelled(cancelled)?;
            let img = GrayImage::from_vec(
                gray.width as usize,
                gray.height as usize,
                gray.width as usize,
                gray.data,
            )
            .ok_or(Error::Invalid("Invalid DjVu image size"))?;
            if img.width() == raw_tw && img.height() == raw_th {
                return Ok(Some(ColorPlane::GrayExact(img)));
            }
            if img.width() > raw_tw || img.height() > raw_th {
                let resampled = img.resample_to_dimensions(raw_tw, raw_th);
                check_cancelled(cancelled)?;
                return Ok(Some(ColorPlane::GrayExact(resampled)));
            }
            let x_lut = build_bilinear_lut(raw_tw, img.width());
            let y_lut = build_bilinear_lut(raw_th, img.height());
            return Ok(Some(ColorPlane::GrayScaled { img, x_lut, y_lut }));
        }
        let pm = bg_ref
            .to_rgb_subsample(sub as u32)
            .map_err(|_| Error::Invalid("Invalid IW44 background layer"))?;
        check_cancelled(cancelled)?;
        let pm_w = pm.width as usize;
        let pm_h = pm.height as usize;
        if pm_w > raw_tw || pm_h > raw_th {
            let img = rgb(pm)?;
            check_cancelled(cancelled)?;
            let resampled = img.resample_to_dimensions(raw_tw, raw_th);
            check_cancelled(cancelled)?;
            return Ok(Some(ColorPlane::RgbExact(resampled)));
        }
        if pm_w == raw_tw && pm_h == raw_th {
            return Ok(Some(ColorPlane::RgbExact(rgb(pm)?)));
        }
        let x_lut = build_bilinear_lut(raw_tw, pm_w);
        let y_lut = build_bilinear_lut(raw_th, pm_h);
        return Ok(Some(ColorPlane::RgbaScaled {
            pm: std::sync::Arc::new(pm),
            x_lut,
            y_lut,
        }));
    }
    if let Some(bytes) = page.raw_chunk(b"BGjp") {
        let img = jpeg_layer(bytes)?;
        check_cancelled(cancelled)?;
        if img.width() == raw_tw && img.height() == raw_th {
            return Ok(Some(ColorPlane::RgbExact(img)));
        }
        if img.width() > raw_tw || img.height() > raw_th {
            let resampled = img.resample_to_dimensions(raw_tw, raw_th);
            check_cancelled(cancelled)?;
            return Ok(Some(ColorPlane::RgbExact(resampled)));
        }
        let x_lut = build_bilinear_lut(raw_tw, img.width());
        let y_lut = build_bilinear_lut(raw_th, img.height());
        return Ok(Some(ColorPlane::RgbScaled { img, x_lut, y_lut }));
    }
    Ok(Some(ColorPlane::Uniform([255, 255, 255])))
}

fn decode_fg_plane(
    page: &DjVuPage,
    raw_tw: usize,
    raw_th: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<ColorPlane>> {
    check_cancelled(cancelled)?;
    if page.raw_chunk(b"FG44").is_some() {
        let pm = page
            .decoded_fg44()
            .ok_or(Error::Invalid("Invalid DjVu FG44 layer"))?;
        check_cancelled(cancelled)?;
        let pm_w = pm.width as usize;
        let pm_h = pm.height as usize;
        if !iw44_reduction_is_legal(page.width() as usize, page.height() as usize, pm_w, pm_h) {
            return Ok(None);
        }
        if pm_w > raw_tw || pm_h > raw_th {
            let mut data = Vec::with_capacity(pm_w * pm_h * 3);
            for px in pm.data.chunks_exact(4) {
                data.extend_from_slice(&px[..3]);
            }
            check_cancelled(cancelled)?;
            let img = image(pm_w, pm_h, data)?;
            let resampled = img.resample_to_dimensions(raw_tw, raw_th);
            check_cancelled(cancelled)?;
            return Ok(Some(ColorPlane::RgbExact(resampled)));
        }
        let x_lut = build_bilinear_lut(raw_tw, pm_w);
        let y_lut = build_bilinear_lut(raw_th, pm_h);
        return Ok(Some(ColorPlane::RgbaScaled { pm, x_lut, y_lut }));
    }
    if let Some(bytes) = page.raw_chunk(b"FGjp") {
        let img = jpeg_layer(bytes)?;
        check_cancelled(cancelled)?;
        if img.width() == raw_tw && img.height() == raw_th {
            return Ok(Some(ColorPlane::RgbExact(img)));
        }
        if img.width() > raw_tw || img.height() > raw_th {
            let resampled = img.resample_to_dimensions(raw_tw, raw_th);
            check_cancelled(cancelled)?;
            return Ok(Some(ColorPlane::RgbExact(resampled)));
        }
        let x_lut = build_bilinear_lut(raw_tw, img.width());
        let y_lut = build_bilinear_lut(raw_th, img.height());
        return Ok(Some(ColorPlane::RgbScaled { img, x_lut, y_lut }));
    }
    Ok(Some(ColorPlane::Uniform([0, 0, 0])))
}

/// Fast downscaled compound MRC composite directly at `(tw, th)` from the
/// 1-bit JB2/MMR mask and subsampled BG/FG layers. Avoids allocating a full
/// native RGBA pixmap or running a full-resolution software resample while
/// preserving anti-aliased text coverage and exact crop alignment.
#[allow(clippy::too_many_arguments)]
fn downscale_compound_mrc(
    page: &DjVuPage,
    mask: &djvu_rs::Bitmap,
    w: usize,
    h: usize,
    rotation: u16,
    tw: usize,
    th: usize,
    rect: Rectangle,
    format: PixelFormat,
    stride: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Raster>> {
    let (raw_tw, raw_th) = if matches!(rotation, 90 | 270) {
        (th, tw)
    } else {
        (tw, th)
    };
    let Some(bg) = decode_bg_plane(page, raw_tw, raw_th, true, cancelled)? else {
        return Ok(None);
    };
    let Some(fg) = decode_fg_plane(page, raw_tw, raw_th, cancelled)? else {
        return Ok(None);
    };
    let gamma_lut = build_gamma_lut(page);

    let x_taps = AreaTaps::new(w, tw);
    let y_taps = AreaTaps::new(h, th);
    let area = w as u64 * h as u64;
    let half_area = area / 2;
    let min_sx = x_taps.get(rect.x).0;
    let (last_first, last_weights) = x_taps.get(rect.x + rect.width - 1);
    let max_sx = last_first + last_weights.len();
    let row_bytes = (mask.width as usize).div_ceil(8);
    let mut ink_cols = vec![0u32; w];
    let mut bytes = vec![0u8; stride * rect.height];

    for (row_idx, out_row) in bytes.chunks_exact_mut(stride).enumerate() {
        if (row_idx & 63) == 0 {
            check_cancelled(cancelled)?;
        }
        let uy = rect.y + row_idx;
        let (first_y, y_weights) = y_taps.get(uy);
        let row_has_ink = accumulate_mask_row(
            mask,
            w,
            h,
            rotation,
            row_bytes,
            min_sx,
            max_sx,
            first_y,
            y_weights,
            &mut ink_cols,
        );

        for col in 0..rect.width {
            let ux = rect.x + col;
            let (rx, ry) = upright_to_raw(ux, uy, raw_tw, raw_th, rotation);
            let ink_area = if row_has_ink {
                let (first_x, x_weights) = x_taps.get(ux);
                let mut sum = 0u64;
                for (dx, &wx) in x_weights.iter().enumerate() {
                    sum += wx * u64::from(ink_cols[first_x + dx]);
                }
                sum
            } else {
                0
            };

            let [mut r, mut g, mut b] = if ink_area == 0 {
                bg.sample(rx, ry)
            } else if ink_area >= area {
                fg.sample(rx, ry)
            } else {
                let bg_c = bg.sample(rx, ry);
                let fg_c = fg.sample(rx, ry);
                let cov = (((ink_area << 8) + half_area) / area) as u32;
                let icov = 256 - cov;
                [
                    ((icov * u32::from(bg_c[0]) + cov * u32::from(fg_c[0]) + 128) >> 8) as u8,
                    ((icov * u32::from(bg_c[1]) + cov * u32::from(fg_c[1]) + 128) >> 8) as u8,
                    ((icov * u32::from(bg_c[2]) + cov * u32::from(fg_c[2]) + 128) >> 8) as u8,
                ]
            };

            if let Some(lut) = &gamma_lut {
                r = lut[r as usize];
                g = lut[g as usize];
                b = lut[b as usize];
            }
            write_rgb_pixel(out_row, col, r, g, b, format);
        }
    }

    Ok(Some(Raster {
        width: rect.width,
        height: rect.height,
        bytes,
    }))
}

/// Bounded reduced-resolution decode for color IW44 photographs: decodes at
/// the coarsest power-of-two IW44 subsample still covering the target size,
/// resamples to target dimensions, and expands only the output rectangle.
#[allow(clippy::too_many_arguments)]
fn downscale_color_iw44(
    page: &DjVuPage,
    rotation: u16,
    tw: usize,
    th: usize,
    rect: Rectangle,
    format: PixelFormat,
    stride: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Raster>> {
    let (raw_tw, raw_th) = if matches!(rotation, 90 | 270) {
        (th, tw)
    } else {
        (tw, th)
    };
    let Some(bg) = decode_bg_plane(page, raw_tw, raw_th, false, cancelled)? else {
        return Ok(None);
    };
    let gamma_lut = build_gamma_lut(page);
    let mut bytes = vec![0u8; stride * rect.height];
    for (row_idx, out_row) in bytes.chunks_exact_mut(stride).enumerate() {
        if (row_idx & 63) == 0 {
            check_cancelled(cancelled)?;
        }
        let uy = rect.y + row_idx;
        for col in 0..rect.width {
            let ux = rect.x + col;
            let (rx, ry) = upright_to_raw(ux, uy, raw_tw, raw_th, rotation);
            let [mut r, mut g, mut b] = bg.sample(rx, ry);
            if let Some(lut) = &gamma_lut {
                r = lut[r as usize];
                g = lut[g as usize];
                b = lut[b as usize];
            }
            write_rgb_pixel(out_row, col, r, g, b, format);
        }
    }
    Ok(Some(Raster {
        width: rect.width,
        height: rect.height,
        bytes,
    }))
}

/// Exact area-averaged downscale directly from the 1-bit JB2/MMR mask,
/// bit-identical to expanding to native RGB and calling `resample_to_dimensions`.
#[allow(clippy::too_many_arguments)]
fn downscale_bitonal_mask(
    mask: &djvu_rs::Bitmap,
    w: usize,
    h: usize,
    rotation: u16,
    tw: usize,
    th: usize,
    rect: Rectangle,
    format: PixelFormat,
    stride: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Raster> {
    let x_taps = AreaTaps::new(w, tw);
    let y_taps = AreaTaps::new(h, th);
    let area = w as u64 * h as u64;
    let min_sx = x_taps.get(rect.x).0;
    let (last_first, last_weights) = x_taps.get(rect.x + rect.width - 1);
    let max_sx = last_first + last_weights.len();
    let row_bytes = (mask.width as usize).div_ceil(8);
    let mut ink_cols = vec![0u32; w];
    let mut bytes = vec![0u8; stride * rect.height];

    for (row_idx, out_row) in bytes.chunks_exact_mut(stride).enumerate() {
        if (row_idx & 63) == 0 {
            check_cancelled(cancelled)?;
        }
        let (first_y, y_weights) = y_taps.get(rect.y + row_idx);
        let row_has_ink = accumulate_mask_row(
            mask,
            w,
            h,
            rotation,
            row_bytes,
            min_sx,
            max_sx,
            first_y,
            y_weights,
            &mut ink_cols,
        );
        if !row_has_ink {
            for col in 0..rect.width {
                write_gray_pixel(out_row, col, 255, format);
            }
            continue;
        }
        for col in 0..rect.width {
            let (first_x, x_weights) = x_taps.get(rect.x + col);
            let mut ink_area = 0u64;
            for (dx, &wx) in x_weights.iter().enumerate() {
                ink_area += wx * u64::from(ink_cols[first_x + dx]);
            }
            let gray = (((area - ink_area) * 255) / area) as u8;
            write_gray_pixel(out_row, col, gray, format);
        }
    }

    Ok(Raster {
        width: rect.width,
        height: rect.height,
        bytes,
    })
}

/// Bounded reduced-resolution decode for grayscale IW44 photographs: decodes at
/// the coarsest power-of-two IW44 subsample still covering the target size,
/// resamples in 1-byte grayscale space, and expands only the output rectangle.
#[allow(clippy::too_many_arguments)]
fn downscale_grayscale_iw44(
    page: &DjVuPage,
    rotation: u16,
    tw: usize,
    th: usize,
    rect: Rectangle,
    format: PixelFormat,
    stride: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Raster> {
    check_cancelled(cancelled)?;
    let bg = page
        .decoded_bg44()
        .ok_or(Error::Invalid("Invalid DjVu IW44 image"))?;
    check_cancelled(cancelled)?;
    let (raw_tw, raw_th) = if matches!(rotation, 90 | 270) {
        (th, tw)
    } else {
        (tw, th)
    };
    let sub = [8usize, 4, 2, 1]
        .into_iter()
        .find(|&s| {
            (bg.width as usize).div_ceil(s) >= raw_tw && (bg.height as usize).div_ceil(s) >= raw_th
        })
        .unwrap_or(1);
    let mut gray = bg
        .to_gray8_subsample(sub as u32)
        .map_err(|_| Error::Invalid("Invalid grayscale layer"))?;
    check_cancelled(cancelled)?;
    let gamma = page.gamma();
    if gamma > 0.0 && gamma.is_finite() {
        let exponent = gamma / 2.2;
        if (exponent - 1.0).abs() >= 1e-4 {
            let mut lut = [0u8; 256];
            for (i, slot) in lut.iter_mut().enumerate() {
                *slot = ((i as f32 / 255.0).powf(exponent) * 255.0 + 0.5) as u8;
            }
            for px in &mut gray.data {
                *px = lut[*px as usize];
            }
        }
    }
    let gray_image = GrayImage::from_vec(
        gray.width as usize,
        gray.height as usize,
        gray.width as usize,
        gray.data,
    )
    .ok_or(Error::Invalid("Invalid DjVu image size"))?;
    check_cancelled(cancelled)?;
    let scaled = gray_image.resample_to_dimensions(raw_tw, raw_th);
    check_cancelled(cancelled)?;
    let mut bytes = vec![0u8; stride * rect.height];
    for (row_idx, out_row) in bytes.chunks_exact_mut(stride).enumerate() {
        if (row_idx & 63) == 0 {
            check_cancelled(cancelled)?;
        }
        let uy = rect.y + row_idx;
        for col in 0..rect.width {
            let ux = rect.x + col;
            let gray_val = match rotation {
                90 => scaled.get(raw_tw - 1 - uy, ux),
                180 => scaled.get(raw_tw - 1 - ux, raw_th - 1 - uy),
                270 => scaled.get(uy, raw_th - 1 - ux),
                _ => scaled.get(ux, uy),
            };
            write_gray_pixel(out_row, col, gray_val, format);
        }
    }
    Ok(Raster {
        width: rect.width,
        height: rect.height,
        bytes,
    })
}

// Native builds render 600 DPI A3 and larger; wasm32 has a 32-bit heap.
const WASM: bool = cfg!(target_arch = "wasm32");
const MAX_NATIVE_PIXELS: usize = if WASM { 128_000_000 } else { 160_000_000 };
const MAX_TARGET_PIXELS: usize = if WASM { 100_000_000 } else { 160_000_000 };
const MAX_RASTER_BYTES: usize = if WASM {
    256 * 1024 * 1024
} else {
    MAX_TARGET_PIXELS * 4
};

/// Render in upright coordinates. Rectangles are measured on the scaled page.
pub fn render(page: &DjVuPage, options: &RenderOptions) -> Result<Option<Raster>> {
    render_inner(page, options, &|| false)
}

/// Like [`render`], polling `cancelled` between layers, codec steps, and
/// bounded groups of rows. A cancelled render returns [`Error::Cancelled`]
/// without poisoning the page's decoded-layer cache.
pub fn render_cancellable(
    page: &DjVuPage,
    options: &RenderOptions,
    cancelled: impl Fn() -> bool + 'static,
) -> Result<Option<Raster>> {
    let check: Arc<dyn Fn() -> bool> = Arc::new(cancelled);
    if check() {
        return Err(Error::Cancelled);
    }
    let _iw44 = djvu_rs::iw44::push_cancel_check(check.clone());
    let _jb2 = djvu_rs::jb2::push_cancel_check(check.clone());
    let result = render_inner(page, options, check.as_ref());
    if !matches!(result, Ok(Some(_))) && check() {
        // A layer cut short also looks like one the page does not have, and
        // `djvu-rs` remembers it so. Clear only this page's render cache, so
        // that the next render decodes it; shared JB2 dictionaries are never
        // cancelled and stay intact.
        page.evict_render_cache();
        return Err(Error::Cancelled);
    }
    result
}

fn render_inner(
    page: &DjVuPage,
    options: &RenderOptions,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Raster>> {
    check_cancelled(cancelled)?;
    let (w, h, rotation) = dimensions(page);
    if w == 0 || h == 0 || w > 32768 || h > 32768 || w * h > MAX_NATIVE_PIXELS {
        return Err(Error::Invalid("DjVu native dimensions exceed limit"));
    }
    let tw = options.target_width.unwrap_or(w);
    let th = options.target_height.unwrap_or(h);
    if tw == 0 || th == 0 || tw > 32768 || th > 32768 || tw * th > MAX_TARGET_PIXELS {
        return Err(Error::Invalid("DjVu target dimensions exceed limit"));
    }
    let rect = options.rect.unwrap_or(Rectangle {
        x: 0,
        y: 0,
        width: tw,
        height: th,
    });
    let Rectangle {
        x,
        y,
        width,
        height,
    } = rect;
    if width == 0 || height == 0 || x >= tw || y >= th || width > tw - x || height > th - y {
        return Err(Error::Invalid("Invalid DjVu render rectangle"));
    }
    let stride = match options.pixel_format {
        PixelFormat::Pbm => width.div_ceil(8),
        PixelFormat::Rgb => width * 3,
        PixelFormat::Rgba => width * 4,
    };
    if stride * height > MAX_RASTER_BYTES {
        return Err(Error::Invalid("DjVu render buffer exceeds limit"));
    }
    if options.mode == Mode::Mask
        && options.pixel_format == PixelFormat::Pbm
        && rotation == 0
        && options.rect.is_none()
        && (w, h) == (tw, th)
    {
        let Some(mask) = page.extract_mask()? else {
            return Ok(None);
        };
        check_cancelled(cancelled)?;
        if (mask.width as usize, mask.height as usize) == (w, h) {
            return Ok(Some(Raster {
                width,
                height,
                bytes: mask.data,
            }));
        }
    }
    let reduced = tw <= w && th <= h && (tw < w || th < h);
    // A bitonal page above the RGBA pixmap ceiling is composed from its mask
    // at full size too.
    let oversized = (tw, th) == (w, h) && w * h > Pixmap::MAX_PIXELS;
    if reduced || oversized {
        let has_mask = mask_bytes(page).is_some();
        let bitonal_mask = options.mode == Mode::Mask
            || (has_mask
                && (options.mode == Mode::Black
                    || (options.mode == Mode::Color && !has_color_layers(page))));
        if bitonal_mask {
            let mask_arc = page.decoded_mask();
            check_cancelled(cancelled)?;
            let mask_owned = if mask_arc.is_none() {
                page.extract_mask()?
            } else {
                None
            };
            check_cancelled(cancelled)?;
            let mask_ref = mask_arc.as_deref().or(mask_owned.as_ref());
            match mask_ref {
                Some(mask)
                    if (mask.width as usize, mask.height as usize)
                        == (page.width() as usize, page.height() as usize) =>
                {
                    return downscale_bitonal_mask(
                        mask,
                        w,
                        h,
                        rotation,
                        tw,
                        th,
                        rect,
                        options.pixel_format,
                        stride,
                        cancelled,
                    )
                    .map(Some);
                }
                None if options.mode != Mode::Color => return Ok(None),
                _ => {}
            }
        }
        if reduced
            && has_mask
            && options.mode == Mode::Color
            && page.raw_chunk(b"FGbz").is_none()
            && page.raw_chunk(b"BG2k").is_none()
            && page.raw_chunk(b"FG2k").is_none()
        {
            let mask_arc = page.decoded_mask();
            check_cancelled(cancelled)?;
            let mask_owned = if mask_arc.is_none() {
                page.extract_mask()?
            } else {
                None
            };
            check_cancelled(cancelled)?;
            if let Some(mask) = mask_arc.as_deref().or(mask_owned.as_ref()) {
                if (mask.width as usize, mask.height as usize)
                    == (page.width() as usize, page.height() as usize)
                {
                    if let Some(raster) = downscale_compound_mrc(
                        page,
                        mask,
                        w,
                        h,
                        rotation,
                        tw,
                        th,
                        rect,
                        options.pixel_format,
                        stride,
                        cancelled,
                    )? {
                        return Ok(Some(raster));
                    }
                }
            }
        }
        if reduced
            && !has_mask
            && !matches!(options.mode, Mode::Mask | Mode::Foreground)
            && is_grayscale_bg44(page)
        {
            return downscale_grayscale_iw44(
                page,
                rotation,
                tw,
                th,
                rect,
                options.pixel_format,
                stride,
                cancelled,
            )
            .map(Some);
        }
        if reduced
            && !has_mask
            && w * h >= 2_000_000
            && !matches!(options.mode, Mode::Mask | Mode::Foreground)
            && page.raw_chunk(b"BG44").is_some()
            && page.raw_chunk(b"BGjp").is_none()
            && page.raw_chunk(b"BG2k").is_none()
        {
            if let Some(raster) = downscale_color_iw44(
                page,
                rotation,
                tw,
                th,
                rect,
                options.pixel_format,
                stride,
                cancelled,
            )? {
                return Ok(Some(raster));
            }
        }
    }
    let Some(mut raster) = native(page, options.mode, cancelled)? else {
        return Ok(None);
    };
    let (mut x, mut y) = (x, y);
    if (raster.width(), raster.height()) != (tw, th) {
        check_cancelled(cancelled)?;
        raster = raster.resample_region((tw, th), (x, y), (width, height));
        check_cancelled(cancelled)?;
        (x, y) = (0, 0);
    }
    if options.pixel_format == PixelFormat::Rgb
        && (raster.width(), raster.height()) == (width, height)
    {
        return Ok(Some(Raster {
            width,
            height,
            bytes: raster.into_data(),
        }));
    }
    let mut bytes = vec![0; stride * height];
    for (row, out) in bytes.chunks_exact_mut(stride).enumerate() {
        if (row & 63) == 0 {
            check_cancelled(cancelled)?;
        }
        let src = &raster.row(y + row)[x * 3..(x + width) * 3];
        match options.pixel_format {
            PixelFormat::Rgb => out.copy_from_slice(src),
            PixelFormat::Rgba => {
                for (pixel, color) in out.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
                    pixel[..3].copy_from_slice(color);
                    pixel[3] = 255;
                }
            }
            PixelFormat::Pbm => {
                for (i, c) in src.chunks_exact(3).enumerate() {
                    if u16::from(c[0]) + u16::from(c[1]) + u16::from(c[2]) < 384 {
                        out[i / 8] |= 128 >> (i % 8);
                    }
                }
            }
        }
    }
    Ok(Some(Raster {
        width,
        height,
        bytes,
    }))
}
