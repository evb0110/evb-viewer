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

fn colored_ink(rgb: &[u8]) -> bool {
    let (mut nonwhite, mut colored, mut weight) = (0u64, 0u64, 0u64);
    let mut sums = [0u64; 3];
    for c in rgb.chunks_exact(3) {
        let min = c[0].min(c[1]).min(c[2]);
        let max = c[0].max(c[1]).max(c[2]);
        if min < 245 {
            nonwhite += 1;
            colored += u64::from(max - min > 12);
        }
        if max < 230 {
            let w = u64::from(255 - max);
            weight += w;
            for (sum, &v) in sums.iter_mut().zip(c) {
                *sum += u64::from(v) * w;
            }
        }
    }
    if weight == 0 || colored * 20 <= nonwhite {
        return false;
    }
    let [r, g, b] = sums.map(|v| (v + weight / 2) / weight);
    let max = r.max(g).max(b);
    max >= 80 && max - r.min(g).min(b) > 24
}

fn layer(page: &DjVuPage, mode: Mode) -> Result<Option<Raster>> {
    let (w, h, _) = dimensions(page);
    let (id, default) = if mode == Mode::Background {
        (b"BG44", 1)
    } else {
        (b"FG44", 12)
    };
    let (width, height) = page
        .raw_chunk(id)
        .and_then(|b| b.get(4..8))
        .map(|b| {
            (
                u16::from_be_bytes([b[0], b[1]]) as usize,
                u16::from_be_bytes([b[2], b[3]]) as usize,
            )
        })
        .unwrap_or((w.div_ceil(default), h.div_ceil(default)));
    render(
        page,
        &RenderOptions {
            mode,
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
    if let Some(bg) = layer(page, Mode::Background)?.filter(|bg| !flat(&bg.bytes)) {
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
    for (i, color) in rgb.bytes.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        if !mask.get(x, y) {
            continue;
        }
        // JPEG ringing creates adjacent grays even on a single ink.
        let [r, g, b] = *color;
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
            if inks.len() > 6 {
                // Continuous-tone foregrounds keep the previous compact policy.
                if layer(page, Mode::Foreground)?.is_some_and(|fg| colored_ink(&fg.bytes)) {
                    return Ok(None);
                }
                images.push(stencil(&mask, Paint::Ink([0; 3], full))?);
                return Ok(Some(images));
            }
        }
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
