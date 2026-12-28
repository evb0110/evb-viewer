use super::{PdfStrategy, SourceText};
use crate::{
    render,
    render::{dimensions, mask_bytes},
    DjVuPage, Error, Mode, PixelFormat, Raster, RenderOptions, Result,
};
use jbig2_codec::{encode_pdf_generic, Bilevel};
use jpeg_encoder::{ColorType, Encoder};

pub(super) struct Image {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub mask: bool,
}
pub(super) struct Page {
    pub points: [f32; 2],
    pub images: Vec<Image>,
    pub text: SourceText,
}

fn jpeg(raster: Raster, quality: u8) -> Result<Image> {
    let mut bytes = Vec::new();
    Encoder::new(&mut bytes, quality)
        .encode(
            &raster.bytes,
            raster.width as u16,
            raster.height as u16,
            ColorType::Rgb,
        )
        .map_err(|_| Error::Invalid("Cannot encode DjVu JPEG"))?;
    Ok(Image {
        width: raster.width as u32,
        height: raster.height as u32,
        bytes,
        mask: false,
    })
}

fn flat(rgb: &[u8]) -> bool {
    let (mut low, mut high, mut nonwhite, mut colored) = (255, 0, 0u64, 0u64);
    for c in rgb.chunks_exact(3) {
        let min = c[0].min(c[1]).min(c[2]);
        let max = c[0].max(c[1]).max(c[2]);
        low = low.min(min);
        high = high.max(max);
        if min < 245 {
            nonwhite += 1;
            colored += u64::from(max - min > 12);
        }
    }
    let total = (rgb.len() / 3) as u64;
    nonwhite * 500 <= total || (low >= 220 && high - low <= 20 && colored * 50 <= total)
}

// PDF stencils paint every covered pixel black. Inspect the actual ink,
// since averaging a reduced foreground can hide even a whole white glyph.
fn black_ink(page: &DjVuPage) -> Result<bool> {
    if page.raw_chunk(b"FG2k").is_some() {
        return Ok(false);
    }
    if let Some(data) = page.raw_chunk(b"FGbz") {
        // The palette precedes the compressed blit indices. Preserve compact
        // dark neutral scans without decoding the index stream twice.
        let [0 | 128, hi, lo, rest @ ..] = data else {
            return Ok(false);
        };
        let count = usize::from(u16::from_be_bytes([*hi, *lo]));
        if count == 0
            || !rest.get(..count * 3).is_some_and(|palette| {
                palette
                    .chunks_exact(3)
                    .all(|c| c[0] == c[1] && c[1] == c[2] && c[0] < 40)
            })
        {
            return Ok(false);
        }
    }
    if page.raw_chunk(b"FG44").is_some() {
        return Ok(page
            .decoded_fg44()
            .is_some_and(|fg| fg.data.chunks_exact(4).all(|pixel| pixel[..3] == [0; 3])));
    }
    if let Some(bytes) = page.raw_chunk(b"FGjp") {
        return Ok(render::jpeg_layer(bytes)?.data().iter().all(|&v| v == 0));
    }
    Ok(true)
}

fn background(page: &DjVuPage) -> Result<Option<Raster>> {
    let (w, h, _) = dimensions(page);
    let (width, height) = page
        .raw_chunk(b"BG44")
        .and_then(|b| b.get(4..8))
        .map(|b| {
            (
                u16::from_be_bytes([b[0], b[1]]) as usize,
                u16::from_be_bytes([b[2], b[3]]) as usize,
            )
        })
        .unwrap_or((w, h));
    render(
        page,
        &RenderOptions {
            mode: Mode::Background,
            target_width: Some(width),
            target_height: Some(height),
            ..Default::default()
        },
    )
}

fn compact_layers(page: &DjVuPage, quality: u8) -> Result<Option<Vec<Image>>> {
    if mask_bytes(page).unwrap_or(0) < 128 {
        return Ok(None);
    }
    if !black_ink(page)? {
        return Ok(None);
    }
    let Some(mask) = render(
        page,
        &RenderOptions {
            mode: Mode::Mask,
            pixel_format: PixelFormat::Pbm,
            ..Default::default()
        },
    )?
    else {
        return Ok(None);
    };
    let mut images = Vec::new();
    if let Some(bg) = background(page)? {
        if !flat(&bg.bytes) {
            images.push(jpeg(bg, quality)?);
        }
    }
    let width = mask.width as u32;
    let height = mask.height as u32;
    let bytes = encode_pdf_generic(Bilevel {
        width,
        height,
        rows: &mask.bytes,
    })
    .map_err(|_| Error::Invalid("Cannot encode DjVu mask"))?;
    images.push(Image {
        width,
        height,
        bytes,
        mask: true,
    });
    Ok(Some(images))
}

pub(super) fn encode(page: &DjVuPage, strategy: PdfStrategy, subsample: u32) -> Result<Page> {
    let (w, h, rotation) = dimensions(page);
    let dpi = f64::from(page.dpi().max(1));
    let points = |v: usize, d: f64| (v as f64 * 72. / d) as f32;
    let (scale, quality, compact) = if strategy == PdfStrategy::CompactDjvuAware {
        let (cap, photo, background) = match subsample {
            1 => (1200., 95, 95),
            2 | 3 => (300., 85, 80),
            _ => (180., 75, 70),
        };
        if rotation == 0 {
            if let Some(images) = compact_layers(page, background)? {
                return Ok(Page {
                    points: [points(w, dpi).max(1.), points(h, dpi).max(1.)],
                    images,
                    text: Default::default(),
                });
            }
        }
        ((dpi / cap).max(1.), photo, true)
    } else {
        (f64::from(subsample), 92, false)
    };
    let size = |v: usize| ((v as f64 / scale).round() as usize).max(1);
    let (width, height) = (size(w), size(h));
    let raster = render(
        page,
        &RenderOptions {
            target_width: Some(width),
            target_height: Some(height),
            ..Default::default()
        },
    )?
    .ok_or(Error::Invalid("Missing DjVu page image"))?;
    let output_dpi = (dpi / scale).round().max(1.);
    let points = if compact {
        [points(w, dpi).max(1.), points(h, dpi).max(1.)]
    } else {
        [points(width, output_dpi), points(height, output_dpi)]
    };
    Ok(Page {
        points,
        images: vec![jpeg(raster, quality)?],
        text: Default::default(),
    })
}

// A small JSON header followed by the unmodified JPEG and JBIG2 streams.
// The job identity already binds a checkpoint to the source and settings.
impl Page {
    pub fn checkpoint(&self) -> Result<Vec<u8>> {
        let sizes: Vec<_> = self
            .images
            .iter()
            .map(|im| (im.width, im.height, im.mask, im.bytes.len()))
            .collect();
        let mut data = serde_json::to_vec(&(self.points, &self.text, sizes))?;
        data.push(b'\n');
        for im in &self.images {
            data.extend_from_slice(&im.bytes);
        }
        Ok(data)
    }

    pub fn restore(data: &[u8]) -> Result<Self> {
        type Header = ([f32; 2], SourceText, Vec<(u32, u32, bool, usize)>);
        let mut parts = data.splitn(2, |&b| b == b'\n');
        let (points, text, sizes): Header =
            serde_json::from_slice(parts.next().unwrap_or_default())?;
        let mut body = parts.next().unwrap_or_default();
        let mut images = Vec::with_capacity(sizes.len());
        for (width, height, mask, size) in sizes {
            let (bytes, rest) = body
                .split_at_checked(size)
                .ok_or(Error::Invalid("Truncated DjVu checkpoint"))?;
            images.push(Image {
                width,
                height,
                mask,
                bytes: bytes.to_vec(),
            });
            body = rest;
        }
        Ok(Self {
            points,
            images,
            text,
        })
    }
}
