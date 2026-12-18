use crate::{DjVuPage, Error, Result};
use djvu_rs::{
    djvu_render::{RenderOptions as NativeOptions, RenderRequest},
    Pixmap, Rotation,
};
use scan_primitives::{GrayImage, RgbImage};
use serde::Deserialize;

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
fn jpeg_layer(bytes: &[u8]) -> Result<RgbImage> {
    use zune_jpeg::{zune_core::bytestream::ZCursor, JpegDecoder};
    let mut decoder = JpegDecoder::new(ZCursor::new(bytes));
    decoder
        .decode_headers()
        .map_err(|_| Error::Invalid("Invalid DjVu JPEG header"))?;
    let info = decoder
        .info()
        .ok_or(Error::Invalid("Missing DjVu JPEG dimensions"))?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w * h > Pixmap::MAX_PIXELS {
        return Err(Error::Invalid("DjVu JPEG dimensions exceed limit"));
    }
    let data = decoder
        .decode()
        .map_err(|_| Error::Invalid("Invalid DjVu JPEG layer"))?;
    image(w, h, data)
}

fn upright_layer(layer: RgbImage, rotation: Rotation) -> RgbImage {
    let (w, h) = (layer.width(), layer.height());
    let mut output = match rotation {
        Rotation::None => return layer,
        Rotation::Ccw90 | Rotation::Cw90 => RgbImage::new(h, w, [0; 3]),
        Rotation::Rot180 => RgbImage::new(w, h, [0; 3]),
    };
    for y in 0..h {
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
    output
}

fn native(page: &DjVuPage, mode: Mode) -> Result<Option<RgbImage>> {
    let (w, h, rotation) = dimensions(page);
    let has_mask = mask_bytes(page).is_some();
    if mode == Mode::Mask || mode == Mode::Black && has_mask {
        let Some(mask) = page.extract_mask()? else {
            return Ok(None);
        };
        let mut out = RgbImage::new(w, h, [255; 3]);
        for y in 0..mask.height as usize {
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
        let gray = bg
            .to_gray8()
            .map_err(|_| Error::Invalid("Invalid grayscale layer"))?;
        let mut bytes = Vec::with_capacity(gray.data.len() * 3);
        for value in gray.data {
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
        let layer = match plane {
            Some(pixmap) => rgb(pixmap)?,
            None => match jpeg {
                Some(bytes) => jpeg_layer(bytes)?,
                None => return Ok(None),
            },
        };
        return Ok(Some(upright_layer(layer, page.rotation())));
    }
    let request = RenderRequest::new(NativeOptions {
        width: page.width().into(),
        height: page.height().into(),
        ..Default::default()
    });
    let mut result = rgb(request.pixmap(page)?)?;
    if mode == Mode::Foreground {
        let Some(mask) = page.extract_mask()? else {
            return Ok(None);
        };
        for (i, pixel) in result.data_mut().chunks_exact_mut(3).enumerate() {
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
fn write_gray_pixel(out: &mut [u8], col: usize, gray: u8, format: PixelFormat) {
    match format {
        PixelFormat::Rgb => {
            let dst = &mut out[col * 3..col * 3 + 3];
            dst[0] = gray;
            dst[1] = gray;
            dst[2] = gray;
        }
        PixelFormat::Rgba => {
            let dst = &mut out[col * 4..col * 4 + 4];
            dst[0] = gray;
            dst[1] = gray;
            dst[2] = gray;
            dst[3] = 255;
        }
        PixelFormat::Pbm => {
            if gray < 128 {
                out[col / 8] |= 128 >> (col % 8);
            }
        }
    }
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
) -> Raster {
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
        ink_cols[min_sx..max_sx].fill(0);
        let (first_y, y_weights) = y_taps.get(rect.y + row_idx);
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
                        }
                    }
                }
                270 => {
                    let mx = sy as u32;
                    for (sx, slot) in ink_cols.iter_mut().enumerate().take(max_sx).skip(min_sx) {
                        if mask.get(mx, (w - 1 - sx) as u32) {
                            *slot += wy;
                        }
                    }
                }
                _ => {}
            }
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

    Raster {
        width: rect.width,
        height: rect.height,
        bytes,
    }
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
) -> Result<Raster> {
    let bg = page
        .decoded_bg44()
        .ok_or(Error::Invalid("Invalid DjVu IW44 image"))?;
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
    let scaled = gray_image.resample_to_dimensions(raw_tw, raw_th);
    let mut bytes = vec![0u8; stride * rect.height];
    for (row_idx, out_row) in bytes.chunks_exact_mut(stride).enumerate() {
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

/// Render in upright coordinates. Rectangles are measured on the scaled page.
pub fn render(page: &DjVuPage, options: &RenderOptions) -> Result<Option<Raster>> {
    let (w, h, rotation) = dimensions(page);
    if w == 0 || h == 0 || w > 32768 || h > 32768 || w * h > 128_000_000 {
        return Err(Error::Invalid("DjVu native dimensions exceed limit"));
    }
    let tw = options.target_width.unwrap_or(w);
    let th = options.target_height.unwrap_or(h);
    if tw == 0 || th == 0 || tw > 32768 || th > 32768 || tw * th > 100_000_000 {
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
    if stride * height > 256 * 1024 * 1024 {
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
        if (mask.width as usize, mask.height as usize) == (w, h) {
            return Ok(Some(Raster {
                width,
                height,
                bytes: mask.data,
            }));
        }
    }
    if tw <= w && th <= h && (tw < w || th < h) {
        let has_mask = mask_bytes(page).is_some();
        let bitonal_mask = options.mode == Mode::Mask
            || (has_mask
                && (options.mode == Mode::Black
                    || (options.mode == Mode::Color && !has_color_layers(page))));
        if bitonal_mask {
            match page.extract_mask()? {
                Some(mask)
                    if (mask.width as usize, mask.height as usize)
                        == (page.width() as usize, page.height() as usize) =>
                {
                    return Ok(Some(downscale_bitonal_mask(
                        &mask,
                        w,
                        h,
                        rotation,
                        tw,
                        th,
                        rect,
                        options.pixel_format,
                        stride,
                    )));
                }
                None if options.mode != Mode::Color => return Ok(None),
                _ => {}
            }
        }
        if !has_mask
            && !matches!(options.mode, Mode::Mask | Mode::Foreground)
            && is_grayscale_bg44(page)
        {
            return Ok(Some(downscale_grayscale_iw44(
                page,
                rotation,
                tw,
                th,
                rect,
                options.pixel_format,
                stride,
            )?));
        }
    }
    let Some(mut raster) = native(page, options.mode)? else {
        return Ok(None);
    };
    if (raster.width(), raster.height()) != (tw, th) {
        raster = raster.resample_to_dimensions(tw, th);
    }
    if options.pixel_format == PixelFormat::Rgb && options.rect.is_none() {
        return Ok(Some(Raster {
            width,
            height,
            bytes: raster.into_data(),
        }));
    }
    let mut bytes = vec![0; stride * height];
    for (row, out) in bytes.chunks_exact_mut(stride).enumerate() {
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
