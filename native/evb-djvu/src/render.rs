use crate::{DjVuPage, Error, Result};
use djvu_rs::{
    djvu_render::{RenderOptions as NativeOptions, RenderRequest},
    Pixmap, Rotation,
};
use scan_primitives::RgbImage;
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

pub(crate) fn dimensions(page: &DjVuPage) -> (usize, usize, u16) {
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
    let Rectangle {
        x,
        y,
        width,
        height,
    } = options.rect.unwrap_or(Rectangle {
        x: 0,
        y: 0,
        width: tw,
        height: th,
    });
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
