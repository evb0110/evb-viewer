use crate::{DjVuPage, Error, Result};
use djvu_rs::{
    djvu_render::{RenderOptions as NativeOptions, RenderRect, RenderRequest},
    Pixmap, Rotation,
};
use scan_primitives::{
    parallel::{join, prelude::*},
    GrayImage, RgbImage,
};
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
impl PixelFormat {
    fn row_bytes(self, width: usize) -> usize {
        match self {
            PixelFormat::Pbm => width.div_ceil(8),
            PixelFormat::Rgb => width * 3,
            PixelFormat::Rgba => width * 4,
        }
    }

    /// Writes one row of RGB; the bits of a 1-bit row start out clear.
    fn write_row(self, rgb: &[u8], out: &mut [u8]) {
        match self {
            PixelFormat::Rgb => out.copy_from_slice(rgb),
            PixelFormat::Rgba => {
                for (pixel, color) in out.chunks_exact_mut(4).zip(rgb.chunks_exact(3)) {
                    pixel[..3].copy_from_slice(color);
                    pixel[3] = 255;
                }
            }
            PixelFormat::Pbm => {
                for (i, c) in rgb.chunks_exact(3).enumerate() {
                    if u16::from(c[0]) + u16::from(c[1]) + u16::from(c[2]) < 384 {
                        out[i / 8] |= 128 >> (i % 8);
                    }
                }
            }
        }
    }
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
    data.shrink_to_fit();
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
fn jpeg_layer(bytes: &[u8]) -> Result<RgbImage> {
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

/// Asked now and then by every core: stop?
type Check = Arc<dyn Fn() -> bool + Send + Sync>;

fn check_cancelled(cancelled: &Check) -> Result<()> {
    if cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn upright_layer(layer: RgbImage, rotation: Rotation, cancelled: &Check) -> Result<RgbImage> {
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

/// Whether any rectangle of the page's full size can be composed alone, from
/// layers the page keeps. A JPEG layer is not kept.
pub(crate) fn has_windows(page: &DjVuPage, mode: Mode) -> bool {
    mode == Mode::Color
        && [b"BGjp", b"FGjp"]
            .iter()
            .all(|id| page.raw_chunk(id).is_none())
}

/// `window` of the upright page at its full size.
fn native_window(page: &DjVuPage, window: Rectangle, cancelled: &Check) -> Result<RgbImage> {
    check_cancelled(cancelled)?;
    let request = RenderRequest::new(NativeOptions {
        width: page.width().into(),
        height: page.height().into(),
        ..Default::default()
    });
    rgb(request
        .region(RenderRect {
            x: window.x as u32,
            y: window.y as u32,
            width: window.width as u32,
            height: window.height as u32,
        })
        .pixmap(page)?)
}

fn native(page: &DjVuPage, mode: Mode, cancelled: &Check) -> Result<Option<RgbImage>> {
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
    if w * h > Pixmap::MAX_PIXELS {
        if !has_windows(page, mode) {
            return Err(Error::Invalid("DjVu page dimensions exceed limit"));
        }
        // One pixmap cannot hold the page, so it is drawn in strips.
        let mut bytes = Vec::with_capacity(w * h * 3);
        for y in (0..h).step_by(512) {
            let strip = Rectangle {
                x: 0,
                y,
                width: w,
                height: (h - y).min(512),
            };
            bytes.extend(native_window(page, strip, cancelled)?.into_data());
        }
        return image(w, h, bytes).map(Some);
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
    weights: Vec<u32>,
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
                weights.push((((cell + 1) * out).min(high) - (cell * out).max(low)) as u32);
            }
            spans.push((first as usize, start, weights.len()));
        }
        Self { spans, weights }
    }

    #[inline]
    fn get(&self, index: usize) -> (usize, &[u32]) {
        let (first, start, end) = self.spans[index];
        (first, &self.weights[start..end])
    }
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

/// How much ink of the 1-bit mask falls on each target pixel, as an exact
/// area. Works on the page as stored; the picture is turned at the end.
struct Ink<'a> {
    mask: &'a djvu_rs::Bitmap,
    x_taps: AreaTaps,
    y_taps: AreaTaps,
    /// The ink of a pixel that is covered completely.
    area: u64,
}

impl<'a> Ink<'a> {
    fn new(mask: &'a djvu_rs::Bitmap, (tw, th): (usize, usize)) -> Self {
        let (w, h) = (mask.width as usize, mask.height as usize);
        Self {
            mask,
            x_taps: AreaTaps::new(w, tw),
            y_taps: AreaTaps::new(h, th),
            area: w as u64 * h as u64,
        }
    }

    /// Fills `out` with the ink of target row `y` from column `x` on. False,
    /// with `out` untouched, if the row has none. `columns` is scratch space.
    fn row(&self, y: usize, x: usize, columns: &mut Vec<u32>, out: &mut [u32]) -> bool {
        let w = self.mask.width as usize;
        let row_bytes = w.div_ceil(8);
        let min = self.x_taps.get(x).0;
        let (last, weights) = self.x_taps.get(x + out.len() - 1);
        let max = last + weights.len();
        // Whole bytes of the mask, whose last one may reach past the page.
        columns.resize(row_bytes * 8, 0);
        columns[min..max].fill(0);
        let mut has_ink = false;
        let (first_y, y_weights) = self.y_taps.get(y);
        for (dy, &weight) in y_weights.iter().enumerate() {
            let row = &self.mask.data[(first_y + dy) * row_bytes..][..row_bytes];
            let first = min / 8;
            for (index, &byte) in row[first..max.div_ceil(8)].iter().enumerate() {
                if byte == 0 {
                    continue;
                }
                has_ink = true;
                let slots = &mut columns[(first + index) * 8..][..8];
                for (bit, slot) in slots.iter_mut().enumerate() {
                    let set = u32::from(byte >> (7 - bit)) & 1;
                    *slot = slot.wrapping_add(weight & set.wrapping_neg());
                }
            }
        }
        if has_ink {
            // A row's sums are at most the page area, which fits in 32 bits.
            for (col, slot) in out.iter_mut().enumerate() {
                let (first, weights) = self.x_taps.get(x + col);
                *slot = columns[first..first + weights.len()]
                    .iter()
                    .zip(weights)
                    .fold(0, |sum, (&ink, &weight)| {
                        sum.wrapping_add(ink.wrapping_mul(weight))
                    });
            }
        }
        has_ink
    }
}

/// Linear interpolation of one axis: two source samples and the weight of the
/// second, out of 256.
type Lut = Vec<(usize, usize, u32)>;

/// The colours of one layer at the target size.
enum ColorPlane {
    Uniform([u8; 3]),
    Samples {
        data: Vec<u8>,
        channels: usize,
        width: usize,
        /// Interpolates a layer that is smaller than the target.
        stretch: Option<(Lut, Lut)>,
    },
}

/// The two source rows last stretched to the target width, scaled by 256.
/// Neighbouring target rows use the same ones.
#[derive(Default)]
struct Stretched {
    rows: [(Option<usize>, Vec<u16>); 2],
}

impl ColorPlane {
    /// `data` stretched to the target, which it already has or is smaller than.
    fn stretched(data: Vec<u8>, channels: usize, from: (usize, usize), to: (usize, usize)) -> Self {
        Self::Samples {
            data,
            channels,
            width: from.0,
            stretch: (from != to).then(|| {
                (
                    build_bilinear_lut(to.0, from.0),
                    build_bilinear_lut(to.1, from.1),
                )
            }),
        }
    }

    fn rgb(img: RgbImage, target: (usize, usize)) -> Self {
        let size = (img.width(), img.height());
        if size.0 > target.0 || size.1 > target.1 {
            return Self::stretched(
                img.resample_to_dimensions(target.0, target.1).into_data(),
                3,
                target,
                target,
            );
        }
        Self::stretched(img.into_data(), 3, size, target)
    }

    fn rgba(pm: &Pixmap, target: (usize, usize)) -> Result<Self> {
        let (w, h) = (pm.width as usize, pm.height as usize);
        let data = pm.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]);
        Ok(Self::rgb(image(w, h, data.collect())?, target))
    }

    /// Writes the RGB of target row `y` from column `x` on.
    fn row(&self, y: usize, x: usize, cache: &mut Stretched, out: &mut [u8]) {
        let (data, channels, width, stretch) = match self {
            Self::Uniform(color) => {
                out.chunks_exact_mut(3)
                    .for_each(|p| p.copy_from_slice(color));
                return;
            }
            Self::Samples {
                data,
                channels,
                width,
                stretch,
            } => (data, *channels, *width, stretch),
        };
        let source = |y: usize| &data[y * width * channels..][..width * channels];
        let Some((x_lut, y_lut)) = stretch else {
            let row = &source(y)[x * channels..];
            if channels == 3 {
                out.copy_from_slice(&row[..out.len()]);
            } else {
                for (pixel, &gray) in out.chunks_exact_mut(3).zip(row) {
                    pixel.fill(gray);
                }
            }
            return;
        };
        let (y0, y1, fy) = y_lut[y];
        if cache.rows[1].0 == Some(y0) {
            cache.rows.swap(0, 1);
        }
        for (slot, y) in cache.rows.iter_mut().zip([y0, y1]) {
            if slot.0 == Some(y) {
                continue;
            }
            let row = source(y);
            slot.0 = Some(y);
            slot.1.resize(out.len(), 0);
            if channels == 3 {
                stretch_row::<3>(row, &x_lut[x..], &mut slot.1);
            } else {
                stretch_row::<1>(row, &x_lut[x..], &mut slot.1);
            }
        }
        let [(_, top), (_, bottom)] = &cache.rows;
        for ((value, &top), &bottom) in out.iter_mut().zip(top).zip(bottom) {
            let sum = u32::from(top)
                .wrapping_mul(256 - fy)
                .wrapping_add(u32::from(bottom).wrapping_mul(fy));
            *value = (sum.wrapping_add(32768) >> 16) as u8;
        }
    }
}

/// One source row stretched along its axis to RGB, scaled by 256.
fn stretch_row<const CHANNELS: usize>(row: &[u8], lut: &[(usize, usize, u32)], out: &mut [u16]) {
    let (pixels, _) = row.as_chunks::<CHANNELS>();
    for (pixel, &(x0, x1, fx)) in out.as_chunks_mut::<3>().0.iter_mut().zip(lut) {
        let (left, right) = (&pixels[x0], &pixels[x1]);
        for (channel, value) in pixel.iter_mut().enumerate() {
            let at = channel % CHANNELS;
            let left = u32::from(left[at]).wrapping_mul(256 - fx);
            *value = left.wrapping_add(u32::from(right[at]).wrapping_mul(fx)) as u16;
        }
    }
}

/// `rect` of the upright target on the target as stored.
fn raw_rect(rect: Rectangle, (tw, th): (usize, usize), rotation: Rotation) -> Rectangle {
    let Rectangle {
        x,
        y,
        width,
        height,
    } = rect;
    match rotation {
        Rotation::None => rect,
        Rotation::Ccw90 => Rectangle {
            x: tw - y - height,
            y: x,
            width: height,
            height: width,
        },
        Rotation::Rot180 => Rectangle {
            x: tw - x - width,
            y: th - y - height,
            width,
            height,
        },
        Rotation::Cw90 => Rectangle {
            x: y,
            y: th - x - width,
            width: height,
            height: width,
        },
    }
}

/// Rows are composed in this many bands side by side. More brought nothing in
/// measurements.
const BANDS: usize = 4;

/// Fills the rows of `rect`, band by band on the free cores. `row` writes RGB.
fn compose_rows(
    rect: Rectangle,
    format: PixelFormat,
    cancelled: &Check,
    row: impl Fn(&mut Scratch, usize, &mut [u8]) + Sync,
) -> Result<Raster> {
    let stride = format.row_bytes(rect.width);
    let mut bytes = vec![0; stride * rect.height];
    let band = rect.height.div_ceil(BANDS);
    bytes
        .par_chunks_mut(stride * band)
        .enumerate()
        .for_each(|(index, rows)| {
            let mut scratch = Scratch::default();
            let mut line = vec![0; rect.width * 3];
            for (y, out) in rows.chunks_exact_mut(stride).enumerate() {
                if cancelled() {
                    return;
                }
                let y = rect.y + index * band + y;
                if format == PixelFormat::Rgb {
                    row(&mut scratch, y, out);
                } else {
                    row(&mut scratch, y, &mut line);
                    format.write_row(&line, out);
                }
            }
        });
    check_cancelled(cancelled)?;
    Ok(Raster {
        width: rect.width,
        height: rect.height,
        bytes,
    })
}

#[derive(Default)]
struct Scratch {
    columns: Vec<u32>,
    ink: Vec<u32>,
    background: Stretched,
    foreground: Stretched,
    ink_color: Vec<u8>,
}

/// The dots of `rect`: the background, and the foreground's colour where the
/// mask has ink.
fn compose(
    background: &ColorPlane,
    ink: Option<(&Ink, &ColorPlane)>,
    gamma: Option<[u8; 256]>,
    rect: Rectangle,
    format: PixelFormat,
    cancelled: &Check,
) -> Result<Raster> {
    compose_rows(rect, format, cancelled, |scratch, y, out| {
        background.row(y, rect.x, &mut scratch.background, out);
        if let Some((ink, foreground)) = ink {
            scratch.ink.resize(rect.width, 0);
            if ink.row(y, rect.x, &mut scratch.columns, &mut scratch.ink) {
                scratch.ink_color.resize(out.len(), 0);
                foreground.row(y, rect.x, &mut scratch.foreground, &mut scratch.ink_color);
                for ((pixel, color), &covered) in out
                    .chunks_exact_mut(3)
                    .zip(scratch.ink_color.chunks_exact(3))
                    .zip(&scratch.ink)
                {
                    if covered == 0 {
                        continue;
                    }
                    let share = (((u64::from(covered) << 8) + ink.area / 2) / ink.area) as u32;
                    for (value, &color) in pixel.iter_mut().zip(color) {
                        *value =
                            (((256 - share) * u32::from(*value) + share * u32::from(color) + 128)
                                >> 8) as u8;
                    }
                }
            }
        }
        if let Some(lut) = &gamma {
            for value in out {
                *value = lut[usize::from(*value)];
            }
        }
    })
}

/// The dots of `rect` of a page that is only its mask, black on white.
fn compose_bitonal(
    ink: &Ink,
    rect: Rectangle,
    format: PixelFormat,
    cancelled: &Check,
) -> Result<Raster> {
    compose_rows(rect, format, cancelled, |scratch, y, out| {
        out.fill(255);
        scratch.ink.resize(rect.width, 0);
        if ink.row(y, rect.x, &mut scratch.columns, &mut scratch.ink) {
            for (pixel, &covered) in out.chunks_exact_mut(3).zip(&scratch.ink) {
                if covered != 0 {
                    pixel.fill(((ink.area - u64::from(covered)) * 255 / ink.area) as u8);
                }
            }
        }
    })
}

fn build_bilinear_lut(out_len: usize, src_len: usize) -> Lut {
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
    target: (usize, usize),
    allow_relaxed_bg_subsample: bool,
    cancelled: &Check,
) -> Result<Option<ColorPlane>> {
    check_cancelled(cancelled)?;
    let (raw_tw, raw_th) = target;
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
            let mut size = (gray.width as usize, gray.height as usize);
            let mut data = gray.data;
            if size.0 > raw_tw || size.1 > raw_th {
                data = GrayImage::from_vec(size.0, size.1, size.0, data)
                    .ok_or(Error::Invalid("Invalid DjVu image size"))?
                    .resample_to_dimensions(raw_tw, raw_th)
                    .into_data();
                size = target;
            }
            return Ok(Some(ColorPlane::stretched(data, 1, size, target)));
        }
        let pm = bg_ref
            .to_rgb_subsample(sub as u32)
            .map_err(|_| Error::Invalid("Invalid IW44 background layer"))?;
        check_cancelled(cancelled)?;
        return Ok(Some(ColorPlane::rgb(rgb(pm)?, target)));
    }
    match page.raw_chunk(b"BGjp") {
        Some(bytes) => Ok(Some(ColorPlane::rgb(jpeg_layer(bytes)?, target))),
        None => Ok(Some(ColorPlane::Uniform([255; 3]))),
    }
}

fn decode_fg_plane(
    page: &DjVuPage,
    target: (usize, usize),
    cancelled: &Check,
) -> Result<Option<ColorPlane>> {
    check_cancelled(cancelled)?;
    if page.raw_chunk(b"FG44").is_some() {
        let pm = page
            .decoded_fg44()
            .ok_or(Error::Invalid("Invalid DjVu FG44 layer"))?;
        check_cancelled(cancelled)?;
        if !iw44_reduction_is_legal(
            page.width() as usize,
            page.height() as usize,
            pm.width as usize,
            pm.height as usize,
        ) {
            return Ok(None);
        }
        return ColorPlane::rgba(&pm, target).map(Some);
    }
    match page.raw_chunk(b"FGjp") {
        Some(bytes) => Ok(Some(ColorPlane::rgb(jpeg_layer(bytes)?, target))),
        None => Ok(Some(ColorPlane::Uniform([0; 3]))),
    }
}

/// The mask at full size, if it covers the page.
fn page_mask(page: &DjVuPage) -> Result<Option<Arc<djvu_rs::Bitmap>>> {
    match page.decoded_mask() {
        Some(mask) => Ok(Some(mask)),
        None => Ok(page.extract_mask()?.map(Arc::new)),
    }
}

/// Runs a layer's decoder on the current core so that it can be stopped.
fn stoppable<R>(cancelled: &Check, decode: impl FnOnce() -> R) -> R {
    let _iw44 = djvu_rs::iw44::push_cancel_check(cancelled.clone());
    let _jb2 = djvu_rs::jb2::push_cancel_check(cancelled.clone());
    decode()
}

/// `rect` of a page of three layers, reduced. The layers are decoded side by
/// side, the colours only as finely as the target shows them.
fn reduced_compound(
    page: &DjVuPage,
    target: (usize, usize),
    rect: Rectangle,
    format: PixelFormat,
    cancelled: &Check,
) -> Result<Option<Raster>> {
    let (mask, (background, foreground)) = join(
        || stoppable(cancelled, || page_mask(page)),
        || {
            join(
                || stoppable(cancelled, || decode_bg_plane(page, target, true, cancelled)),
                || stoppable(cancelled, || decode_fg_plane(page, target, cancelled)),
            )
        },
    );
    check_cancelled(cancelled)?;
    let (Some(mask), Some(background), Some(foreground)) = (mask?, background?, foreground?) else {
        return Ok(None);
    };
    if (mask.width, mask.height) != (page.width().into(), page.height().into()) {
        return Ok(None);
    }
    let ink = Ink::new(&mask, target);
    let ink = Some((&ink, &foreground));
    compose(
        &background,
        ink,
        build_gamma_lut(page),
        rect,
        format,
        cancelled,
    )
    .map(Some)
}

/// Bounded reduced-resolution decode for grayscale IW44 photographs: decodes at
/// the coarsest power-of-two IW44 subsample still covering the target size,
/// resamples in 1-byte grayscale space, and expands only the output rectangle.
fn downscale_grayscale_iw44(
    page: &DjVuPage,
    (raw_tw, raw_th): (usize, usize),
    rect: Rectangle,
    format: PixelFormat,
    cancelled: &Check,
) -> Result<Raster> {
    check_cancelled(cancelled)?;
    let bg = page
        .decoded_bg44()
        .ok_or(Error::Invalid("Invalid DjVu IW44 image"))?;
    check_cancelled(cancelled)?;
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
    let gray = ColorPlane::stretched(scaled.into_data(), 1, (raw_tw, raw_th), (raw_tw, raw_th));
    compose(&gray, None, None, rect, format, cancelled)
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
    render_inner(page, options, &(Arc::new(|| false) as Check))
}

/// Like [`render`], polling `cancelled` between layers, codec steps, and
/// bounded groups of rows. A cancelled render returns [`Error::Cancelled`]
/// without poisoning the page's decoded-layer cache.
pub fn render_cancellable(
    page: &DjVuPage,
    options: &RenderOptions,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<Option<Raster>> {
    let check: Check = Arc::new(cancelled);
    if check() {
        return Err(Error::Cancelled);
    }
    let result = stoppable(&check, || render_inner(page, options, &check));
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

/// The dots of `rect`, not turned yet, if the page can be composed from its
/// layers at the target size. `None` asks for the page at full size.
fn composed(
    page: &DjVuPage,
    mode: Mode,
    (w, h): (usize, usize),
    (tw, th): (usize, usize),
    rect: Rectangle,
    format: PixelFormat,
    cancelled: &Check,
) -> Result<Option<Raster>> {
    let reduced = tw <= w && th <= h && (tw < w || th < h);
    // A bitonal page above the RGBA pixmap ceiling is composed from its mask
    // at full size too.
    let oversized = (tw, th) == (w, h) && w * h > Pixmap::MAX_PIXELS;
    if !reduced && !oversized {
        return Ok(None);
    }
    let target = match page.rotation() {
        Rotation::None | Rotation::Rot180 => (tw, th),
        Rotation::Ccw90 | Rotation::Cw90 => (th, tw),
    };
    let rect = raw_rect(rect, target, page.rotation());
    let has_mask = mask_bytes(page).is_some();
    if mode == Mode::Mask
        || has_mask && (mode == Mode::Black || mode == Mode::Color && !has_color_layers(page))
    {
        return match page_mask(page)? {
            Some(mask)
                if (mask.width, mask.height) == (page.width().into(), page.height().into()) =>
            {
                check_cancelled(cancelled)?;
                compose_bitonal(&Ink::new(&mask, target), rect, format, cancelled).map(Some)
            }
            _ => Ok(None),
        };
    }
    let has = |id| page.raw_chunk(id).is_some();
    if !reduced || has(b"BG2k") {
        return Ok(None);
    }
    if has_mask {
        if mode != Mode::Color || has(b"FGbz") || has(b"FG2k") {
            return Ok(None);
        }
        return reduced_compound(page, target, rect, format, cancelled);
    }
    if mode == Mode::Foreground {
        return Ok(None);
    }
    if is_grayscale_bg44(page) {
        return downscale_grayscale_iw44(page, target, rect, format, cancelled).map(Some);
    }
    if w * h < 2_000_000 || !has(b"BG44") || has(b"BGjp") {
        return Ok(None);
    }
    let Some(background) = decode_bg_plane(page, target, false, cancelled)? else {
        return Ok(None);
    };
    compose(
        &background,
        None,
        build_gamma_lut(page),
        rect,
        format,
        cancelled,
    )
    .map(Some)
}

fn render_inner(
    page: &DjVuPage,
    options: &RenderOptions,
    cancelled: &Check,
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
    let Rectangle { width, height, .. } = rect;
    if width == 0
        || height == 0
        || rect.x >= tw
        || rect.y >= th
        || width > tw - rect.x
        || height > th - rect.y
    {
        return Err(Error::Invalid("Invalid DjVu render rectangle"));
    }
    let stride = options.pixel_format.row_bytes(width);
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
    let (mut x, mut y) = (0, 0);
    // A turned page is turned as RGB.
    let format = match rotation {
        0 => options.pixel_format,
        _ => PixelFormat::Rgb,
    };
    let raster = match composed(
        page,
        options.mode,
        (w, h),
        (tw, th),
        rect,
        format,
        cancelled,
    )? {
        Some(raster) if rotation == 0 => return Ok(Some(raster)),
        Some(raster) => {
            let raster = image(raster.width, raster.height, raster.bytes)?;
            upright_layer(raster, page.rotation(), cancelled)?
        }
        None if options.rect.is_some() && tw >= w && th >= h && has_windows(page, options.mode) => {
            // Decodes the layers here, once and where the stop reaches them.
            let dot = Rectangle {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            };
            native_window(page, dot, cancelled)?;
            let mut bytes = vec![0; stride * height];
            RgbImage::enlarge_window(
                (w, h),
                (tw, th),
                (rect.x, rect.y),
                width,
                &mut bytes,
                stride,
                |x, y, width, height| {
                    let window = Rectangle {
                        x,
                        y,
                        width,
                        height,
                    };
                    native_window(page, window, cancelled)
                },
                |rgb, out| options.pixel_format.write_row(rgb, out),
            )?;
            return Ok(Some(Raster {
                width,
                height,
                bytes,
            }));
        }
        None => {
            let Some(raster) = native(page, options.mode, cancelled)? else {
                return Ok(None);
            };
            check_cancelled(cancelled)?;
            if (raster.width(), raster.height()) == (tw, th) {
                (x, y) = (rect.x, rect.y);
                raster
            } else {
                raster.resample_region((tw, th), (rect.x, rect.y), (width, height))
            }
        }
    };
    check_cancelled(cancelled)?;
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
        options.pixel_format.write_row(src, out);
    }
    Ok(Some(Raster {
        width,
        height,
        bytes,
    }))
}
