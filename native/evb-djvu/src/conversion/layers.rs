use super::{PdfStrategy, SourceText};
use crate::{
    render,
    render::{dimensions, mask_bytes},
    DjVuPage, Error, Mode, Raster, RenderOptions, Result,
};
use djvu_rs::Bitmap;
use jbig2_codec::{encode_pdf_generic, Bilevel};
use jpeg_encoder::{ColorType, Encoder};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) enum Paint {
    Photo,
    Clip,
    Ink([u8; 3], [f64; 4]),
}

pub(super) struct Image {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub paint: Paint,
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
        paint: Paint::Photo,
    })
}

// Overlap the windows so a stroke on a tile boundary still meets the paper.
// Allow small IW44 fluctuations and gradual shading, regardless of page size.
fn flat(bg: &Raster) -> bool {
    let rows = bg.bytes.as_chunks::<3>().0;
    for y in (0..bg.height).step_by(4) {
        for x in (0..bg.width).step_by(4) {
            let mut low = [255; 3];
            let mut high = [0; 3];
            for row in y..(y + 8).min(bg.height) {
                let start = row * bg.width + x;
                for pixel in &rows[start..start + (bg.width - x).min(8)] {
                    for i in 0..3 {
                        low[i] = low[i].min(pixel[i]);
                        high[i] = high[i].max(pixel[i]);
                    }
                }
            }
            if (0..3).any(|i| low[i] < 210 || high[i] - low[i] > 8) {
                return false;
            }
        }
    }
    true
}

fn stencil(mask: &Bitmap, paint: Paint) -> Result<Image> {
    let (width, height, rows) = (mask.width, mask.height, &mask.data);
    let bytes = encode_pdf_generic(Bilevel {
        width,
        height,
        rows,
    })
    .map_err(|_| Error::Invalid("Cannot encode DjVu mask"))?;
    Ok(Image {
        width,
        height,
        bytes,
        paint,
    })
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
    let mut images = Vec::new();
    if let Some(bg) = background(page)?.filter(|bg| !flat(bg)) {
        images.push(jpeg(bg, quality)?);
    }
    let Some(mask) = page.extract_mask()? else {
        return Ok(None);
    };
    let (w, h) = (mask.width, mask.height);
    if (w, h) != (u32::from(page.width()), u32::from(page.height())) {
        return Ok(None);
    }
    let full = [1., 1., 0., 0.];
    if [b"FG44", b"FGjp", b"FGbz", b"FG2k"]
        .iter()
        .all(|id| page.raw_chunk(id).is_none())
    {
        images.push(stencil(&mask, Paint::Ink([0; 3], full))?);
        return Ok(Some(images));
    }
    let mut rgb = render(page, &RenderOptions::default())?
        .ok_or(Error::Invalid("Missing DjVu page image"))?;
    let mut inks = std::collections::BTreeMap::<[u8; 3], Vec<[u32; 4]>>::new();
    let mut levels = [0usize; 256];
    let (mut low, mut high, mut chroma) = (255, 0, 0);
    for (i, color) in rgb.bytes.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        if !mask.get(x, y) {
            continue;
        }
        // JPEG ringing creates adjacent grays even on a single ink.
        let [r, g, b] = *color;
        let (min, max) = (r.min(g).min(b), r.max(g).max(b));
        low = low.min(min);
        high = high.max(max);
        chroma = chroma.max(max - min);
        levels[(usize::from(r) + usize::from(g) + usize::from(b)) / 3] += 1;
        if inks.len() > 6 {
            if high > 128 || chroma > 24 || high - low > 48 {
                break;
            }
            continue;
        }
        if r == g && g == b {
            if let Some(&gray) = inks
                .keys()
                .find(|&&[v, w, z]| v == w && w == z && v.abs_diff(r) <= 2)
            {
                *color = gray;
            }
        }
        let bands = inks.entry(*color).or_default();
        if let Some([l, _, r, b]) = bands.last_mut().filter(|a| y <= a[3] + h / 20) {
            *l = (*l).min(x);
            *r = (*r).max(x + 1);
            *b = y + 1;
        } else {
            bands.push([x, y, x + 1, y + 1]);
        }
    }
    if inks.len() > 6 {
        let mut middle = levels.iter().sum::<usize>() / 2;
        let mut gray = 0;
        while middle >= levels[gray] {
            middle -= levels[gray];
            gray += 1;
        }
        let gray = gray as u8;
        if high > 128 || chroma > 24 || high - gray > 24 || gray - low > 24 {
            // Keep the native colour field behind the original full-resolution glyph edges.
            let Some(fg) = page
                .decoded_fg44()
                .filter(|_| page.raw_chunk(b"FGbz").is_none())
            else {
                return Ok(None);
            };
            let raster = Raster {
                width: fg.width as usize,
                height: fg.height as usize,
                bytes: fg
                    .data
                    .chunks_exact(4)
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect(),
            };
            images.push(stencil(&mask, Paint::Clip)?);
            images.push(jpeg(raster, 95)?);
        } else {
            images.push(stencil(&mask, Paint::Ink([gray; 3], full))?);
        }
        return Ok(Some(images));
    }
    // The complete base prevents a paper-coloured seam between inks.
    let base = inks.pop_first().unwrap_or_default().0;
    images.push(stencil(&mask, Paint::Ink(base, full))?);
    for (color, bands) in inks {
        for [l, t, r, b] in bands {
            let mut part = Bitmap::new(r - l, b - t);
            for y in t..b {
                for x in l..r {
                    let i = (y * w + x) as usize * 3;
                    if mask.get(x, y) && rgb.bytes[i..i + 3] == color {
                        part.set_black(x - l, y - t);
                    }
                }
            }
            let x = |v| f64::from(v) / f64::from(w);
            let y = |v| f64::from(v) / f64::from(h);
            let rect = [x(r - l), y(b - t), x(l), y(h - b)];
            images.push(stencil(&part, Paint::Ink(color, rect))?);
        }
    }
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
            .map(|im| (im.width, im.height, im.paint, im.bytes.len()))
            .collect();
        let mut data = serde_json::to_vec(&(self.points, &self.text, sizes))?;
        data.push(b'\n');
        for im in &self.images {
            data.extend_from_slice(&im.bytes);
        }
        Ok(data)
    }

    pub fn restore(data: &[u8]) -> Result<Self> {
        type Header = ([f32; 2], SourceText, Vec<(u32, u32, Paint, usize)>);
        let mut parts = data.splitn(2, |&b| b == b'\n');
        let (points, text, sizes): Header =
            serde_json::from_slice(parts.next().unwrap_or_default())?;
        let mut body = parts.next().unwrap_or_default();
        let mut images = Vec::with_capacity(sizes.len());
        for (width, height, paint, size) in sizes {
            let (bytes, rest) = body
                .split_at_checked(size)
                .ok_or(Error::Invalid("Truncated DjVu checkpoint"))?;
            images.push(Image {
                width,
                height,
                paint,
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
