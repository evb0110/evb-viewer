//! Owned in-memory OCR page rasters and pixel transforms matching
//! `packages/ocr-core/ppmRaster.ts` and `evb-ml` input conventions.
use super::OcrDiagnostic;
use evb_ml::{
    orientation::{detect_page_orientation, detect_page_orientation_gray, OrientationPrediction},
    page_layout::{analyze_page_layout, analyze_page_layout_gray, PageLayoutAnalysis},
    table_grid::{analyze_table_grid, TableGridAnalysis, TableWordBox},
};
use evb_ocr::{Image, ImageRef as OcrImageRef};
use evb_ocr_policy::{raster::Raster as PolicyRaster, Affine, Rect};
use evb_scan_cleanup::deskew::{detect_skew_gray_slice, detect_skew_rgb_slice, DeskewResult};

/// Tesseract rejects images whose width or height exceeds `i16::MAX`.
const MAX_DESKEW_DIMENSION_PX: usize = i16::MAX as usize;
/// Cap deskewed rasters to the engine's pixel budget (tighter on 32-bit WASM).
#[cfg(target_family = "wasm")]
const MAX_DESKEW_PIXELS: usize = 20_000_000;
#[cfg(not(target_family = "wasm"))]
const MAX_DESKEW_PIXELS: usize = 45_000_000;

/// Packed top-down pixel buffer without stride padding.
#[derive(Clone)]
pub(crate) enum Pixels {
    Gray(Vec<u8>),
    Rgb(Vec<u8>),
}

impl Pixels {
    pub(crate) fn channels(&self) -> usize {
        match self {
            Self::Gray(_) => 1,
            Self::Rgb(_) => 3,
        }
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Gray(data) | Self::Rgb(data) => data,
        }
    }
}

/// Page raster and its coordinate mapping back to the rendered PDF page.
pub(crate) struct OcrRaster {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pixels: Pixels,
    pub(crate) rendered_width_px: Option<f64>,
    pub(crate) rendered_height_px: Option<f64>,
    pub(crate) preprocess_inverse: Option<Affine>,
    pub(crate) diagnostic: Option<OcrDiagnostic>,
}

impl OcrRaster {
    pub(crate) fn from_rgb(width: usize, height: usize, data: Vec<u8>) -> Self {
        Self {
            width,
            height,
            pixels: Pixels::Rgb(data),
            rendered_width_px: None,
            rendered_height_px: None,
            preprocess_inverse: None,
            diagnostic: None,
        }
    }

    pub(crate) fn policy_raster(&self) -> PolicyRaster {
        PolicyRaster {
            width: self.width as f64,
            height: self.height as f64,
            rendered_width_px: self.rendered_width_px,
            rendered_height_px: self.rendered_height_px,
            preprocess_inverse: self.preprocess_inverse,
        }
    }

    /// Collapses exact-grayscale RGB rasters (`r == g && g == b`) in-place to 1-channel Gray,
    /// cutting pixel memory and thresholding/pre-scaling bandwidth by 3x with bit-identical results.
    pub(crate) fn compact_grayscale(&mut self) {
        let Pixels::Rgb(ref mut data) = self.pixels else {
            return;
        };
        let px = self.width * self.height;
        if data.len() != px * 3 || !data.chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]) {
            return;
        }
        let mut owned = std::mem::take(data);
        for i in 0..px {
            owned[i] = owned[i * 3];
        }
        owned.truncate(px);
        owned.shrink_to_fit();
        self.pixels = Pixels::Gray(owned);
    }

    pub(crate) fn as_ocr_image(&self) -> OcrImageRef<'_> {
        match &self.pixels {
            Pixels::Gray(data) => OcrImageRef::Gray {
                width: self.width,
                height: self.height,
                data,
            },
            Pixels::Rgb(data) => OcrImageRef::Rgb {
                width: self.width,
                height: self.height,
                data,
            },
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn to_ocr_image(&self) -> Image {
        match &self.pixels {
            Pixels::Gray(data) => Image::Gray {
                width: self.width,
                height: self.height,
                data: data.clone(),
            },
            Pixels::Rgb(data) => Image::Rgb {
                width: self.width,
                height: self.height,
                data: data.clone(),
            },
        }
    }

    pub(crate) fn detect_orientation(&self) -> OrientationPrediction {
        let w = self.width;
        let h = self.height;
        match &self.pixels {
            Pixels::Gray(data) => detect_page_orientation_gray(w, h, |x, y| data[y * w + x]),
            Pixels::Rgb(data) => detect_page_orientation(w, h, |x, y| {
                let idx = (y * w + x) * 3;
                [data[idx], data[idx + 1], data[idx + 2]]
            }),
        }
    }

    pub(crate) fn analyze_layout(&self) -> PageLayoutAnalysis {
        let w = self.width;
        let h = self.height;
        match &self.pixels {
            Pixels::Gray(data) => analyze_page_layout_gray(w, h, |x, y| data[y * w + x]),
            Pixels::Rgb(data) => analyze_page_layout(w, h, |x, y| {
                let idx = (y * w + x) * 3;
                [data[idx], data[idx + 1], data[idx + 2]]
            }),
        }
    }

    pub(crate) fn analyze_table_grid(
        &self,
        table_bbox: Rect,
        words: &[TableWordBox],
    ) -> Option<TableGridAnalysis> {
        if !table_bbox.iter().all(|v| v.is_finite())
            || table_bbox[0] < 0.0
            || table_bbox[1] < 0.0
            || table_bbox[2] > 1.0
            || table_bbox[3] > 1.0
            || table_bbox[0] >= table_bbox[2]
            || table_bbox[1] >= table_bbox[3]
            || self.width == 0
            || self.height == 0
        {
            return None;
        }
        let w = self.width;
        let h = self.height;
        let x1 = ((table_bbox[0] as f32 * w as f32).floor() as isize)
            .clamp(0, w.saturating_sub(1) as isize) as usize;
        let y1 = ((table_bbox[1] as f32 * h as f32).floor() as isize)
            .clamp(0, h.saturating_sub(1) as isize) as usize;
        let x2 = ((table_bbox[2] as f32 * w as f32).ceil() as isize)
            .clamp((x1 + 1) as isize, w as isize) as usize;
        let y2 = ((table_bbox[3] as f32 * h as f32).ceil() as isize)
            .clamp((y1 + 1) as isize, h as isize) as usize;
        let cw = x2 - x1;
        let ch = y2 - y1;
        let grid = match &self.pixels {
            Pixels::Gray(data) => analyze_table_grid(
                cw,
                ch,
                |x, y| {
                    let v = data[(y1 + y) * w + (x1 + x)];
                    [v, v, v]
                },
                words,
            ),
            Pixels::Rgb(data) => analyze_table_grid(
                cw,
                ch,
                |x, y| {
                    let idx = ((y1 + y) * w + (x1 + x)) * 3;
                    [data[idx], data[idx + 1], data[idx + 2]]
                },
                words,
            ),
        };
        Some(grid)
    }

    /// Corrects a detected clockwise page orientation by rotating
    /// `(360 - detected_degrees) % 360` clockwise and composing the inverse affine.
    pub(crate) fn turned(&self, detected_degrees: u16) -> Option<Self> {
        let correction = (360 - detected_degrees) % 360;
        let (dst_w, dst_h, pixels) =
            rotate_pixels(self.width, self.height, &self.pixels, correction)?;
        let turned_policy = self.policy_raster().turned(detected_degrees);
        Some(Self {
            width: dst_w,
            height: dst_h,
            pixels,
            rendered_width_px: turned_policy.rendered_width_px,
            rendered_height_px: turned_policy.rendered_height_px,
            preprocess_inverse: turned_policy.preprocess_inverse,
            diagnostic: self.diagnostic.clone(),
        })
    }

    pub(crate) fn detect_skew(&self, dpi: f64) -> DeskewResult {
        if self.width == 0 || self.height == 0 {
            return DeskewResult::default();
        }
        match &self.pixels {
            Pixels::Gray(data) => detect_skew_gray_slice(self.width, self.height, data, dpi, 15),
            Pixels::Rgb(rgb) => detect_skew_rgb_slice(self.width, self.height, rgb, dpi, 15),
        }
    }

    /// Straightens a page tilted clockwise by `angle_degrees` using bilinear
    /// resampling on an expanded (and dimension/pixel-bounded) canvas, composing
    /// the exact inverse affine and returning `(raster, effective_scale)`.
    pub(crate) fn deskewed(&self, angle_degrees: f64) -> Option<(Self, f64)> {
        self.deskewed_with_limits(angle_degrees, MAX_DESKEW_DIMENSION_PX, MAX_DESKEW_PIXELS)
    }

    pub(crate) fn deskewed_with_limits(
        &self,
        angle_degrees: f64,
        max_dim: usize,
        max_pixels: usize,
    ) -> Option<(Self, f64)> {
        if self.width == 0
            || self.height == 0
            || !angle_degrees.is_finite()
            || angle_degrees.abs() < 0.05
            || angle_degrees.abs() > 20.0
        {
            return None;
        }
        let (dst_w_f, dst_h_f, inverse, scale) = evb_ocr_policy::raster::inverse_deskew_bounded(
            self.width as f64,
            self.height as f64,
            angle_degrees,
            max_dim as f64,
            max_pixels as f64,
        )?;
        let dst_w = dst_w_f as usize;
        let dst_h = dst_h_f as usize;
        if dst_w == 0
            || dst_h == 0
            || dst_w > max_dim
            || dst_h > max_dim
            || dst_w.saturating_mul(dst_h) > max_pixels
        {
            return None;
        }
        let pixels =
            rotate_pixels_bilinear(self.width, self.height, &self.pixels, dst_w, dst_h, inverse);
        let (policy, _) = self.policy_raster().deskewed_bounded(
            angle_degrees,
            max_dim as f64,
            max_pixels as f64,
        )?;
        Some((
            Self {
                width: dst_w,
                height: dst_h,
                pixels,
                rendered_width_px: policy.rendered_width_px,
                rendered_height_px: policy.rendered_height_px,
                preprocess_inverse: policy.preprocess_inverse,
                diagnostic: self.diagnostic.clone(),
            },
            scale,
        ))
    }

    /// Crops `[left, top, right, bottom]` in pixel coordinates (minimum 4x4).
    pub(crate) fn crop(&self, rect: Rect) -> Option<CroppedRaster> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let left =
            (rect[0].floor() as isize).clamp(0, self.width.saturating_sub(1) as isize) as usize;
        let top =
            (rect[1].floor() as isize).clamp(0, self.height.saturating_sub(1) as isize) as usize;
        let right = (rect[2].ceil() as isize).clamp(left as isize, self.width as isize) as usize;
        let bottom = (rect[3].ceil() as isize).clamp(top as isize, self.height as isize) as usize;
        let width = right.saturating_sub(left);
        let height = bottom.saturating_sub(top);
        if width < 4 || height < 4 {
            return None;
        }
        let channels = self.pixels.channels();
        let src = self.pixels.as_slice();
        let src_stride = self.width * channels;
        let dst_stride = width * channels;
        let mut out = vec![0u8; height * dst_stride];
        for row in 0..height {
            let src_start = (top + row) * src_stride + left * channels;
            let dst_start = row * dst_stride;
            out[dst_start..dst_start + dst_stride]
                .copy_from_slice(&src[src_start..src_start + dst_stride]);
        }
        let pixels = match self.pixels {
            Pixels::Gray(_) => Pixels::Gray(out),
            Pixels::Rgb(_) => Pixels::Rgb(out),
        };
        Some(CroppedRaster {
            raster: Self {
                width,
                height,
                pixels,
                rendered_width_px: None,
                rendered_height_px: None,
                preprocess_inverse: None,
                diagnostic: None,
            },
            left: left as f64,
            top: top as f64,
        })
    }

    /// Copy with straight rules, bars and dark scan margins painted over:
    /// every dark run longer than half an inch along a row or a column.
    /// `None` when the page has no dark pixel.
    pub(crate) fn without_rules(&self, dpi: f64) -> Option<Self> {
        let (width, height) = (self.width, self.height);
        let channels = self.pixels.channels();
        let source = self.pixels.as_slice();
        let level = |i: usize| match source[i * channels..(i + 1) * channels] {
            [r, g, b] => ((u16::from(r) + 2 * u16::from(g) + u16::from(b)) / 4) as u8,
            ref gray => gray[0],
        };
        let mut histogram = [0usize; 256];
        for i in 0..width * height {
            histogram[usize::from(level(i))] += 1;
        }
        let paper = (0..256).max_by_key(|&v| if v >= 64 { histogram[v] } else { 0 })? as u8;
        let dark = |i: usize| level(i) < paper - paper / 4;

        let longest = ((dpi / 2.).round() as usize).max(16);
        let mut out = source.to_vec();
        let mut any = false;
        // The soft edge of a rule goes with it.
        let mut erase = |line: usize, from: usize, to: usize, across: bool| {
            let lines = if across { height } else { width };
            for near in line.saturating_sub(1)..(line + 2).min(lines) {
                for at in from..to {
                    let i = if across {
                        near * width + at
                    } else {
                        at * width + near
                    };
                    out[i * channels..(i + 1) * channels].fill(paper);
                }
            }
        };
        for across in [true, false] {
            let (lines, length) = if across {
                (height, width)
            } else {
                (width, height)
            };
            for line in 0..lines {
                let mut start = 0;
                for at in 0..=length {
                    let ink = at < length
                        && dark(if across {
                            line * width + at
                        } else {
                            at * width + line
                        });
                    any |= ink;
                    if !ink {
                        if at - start > longest {
                            erase(line, start, at, across);
                        }
                        start = at + 1;
                    }
                }
            }
        }
        any.then(|| Self {
            width,
            height,
            pixels: match self.pixels {
                Pixels::Gray(_) => Pixels::Gray(out),
                Pixels::Rgb(_) => Pixels::Rgb(out),
            },
            rendered_width_px: self.rendered_width_px,
            rendered_height_px: self.rendered_height_px,
            preprocess_inverse: self.preprocess_inverse,
            diagnostic: self.diagnostic.clone(),
        })
    }

    /// Four-fifths bilinear resample at pixel centres for Syriac reread,
    /// matching `reducePnmForReread` in `packages/ocr-core/ppmRaster.ts`.
    pub(crate) fn reduce_four_fifths(&self) -> Image {
        let width = self.width;
        let height = self.height;
        let w = ((width as f64 * 0.8).round() as usize).max(1);
        let h = ((height as f64 * 0.8).round() as usize).max(1);
        let channels = self.pixels.channels();
        let src = self.pixels.as_slice();
        let stride = width * channels;
        let mut out = vec![0u8; w * h * channels];
        let mut dest = 0;
        for y in 0..h {
            let v = ((y as f64 + 0.5) * height as f64) / h as f64 - 0.5;
            let top = (v.floor() as isize).clamp(0, height.saturating_sub(1) as isize) as usize;
            let fy = (v - top as f64).clamp(0.0, 1.0);
            let row = top * stride;
            let next = if top + 1 < height { row + stride } else { row };
            for x in 0..w {
                let u = ((x as f64 + 0.5) * width as f64) / w as f64 - 0.5;
                let left = (u.floor() as isize).clamp(0, width.saturating_sub(1) as isize) as usize;
                let fx = (u - left as f64).clamp(0.0, 1.0);
                let right = (left + 1).min(width.saturating_sub(1));
                for c in 0..channels {
                    let a = left * channels + c;
                    let b = right * channels + c;
                    let above = f64::from(src[row + a]) * (1.0 - fx) + f64::from(src[row + b]) * fx;
                    let below =
                        f64::from(src[next + a]) * (1.0 - fx) + f64::from(src[next + b]) * fx;
                    out[dest] = (above * (1.0 - fy) + below * fy).round().clamp(0.0, 255.0) as u8;
                    dest += 1;
                }
            }
        }
        match self.pixels {
            Pixels::Gray(_) => Image::Gray {
                width: w,
                height: h,
                data: out,
            },
            Pixels::Rgb(_) => Image::Rgb {
                width: w,
                height: h,
                data: out,
            },
        }
    }
}

pub(crate) struct CroppedRaster {
    pub(crate) raster: OcrRaster,
    pub(crate) left: f64,
    pub(crate) top: f64,
}

fn rotate_pixels(
    src_w: usize,
    src_h: usize,
    pixels: &Pixels,
    clockwise_degrees: u16,
) -> Option<(usize, usize, Pixels)> {
    if !matches!(clockwise_degrees, 90 | 180 | 270) || src_w == 0 || src_h == 0 {
        return None;
    }
    let dst_w = if clockwise_degrees == 180 {
        src_w
    } else {
        src_h
    };
    let dst_h = if clockwise_degrees == 180 {
        src_h
    } else {
        src_w
    };
    let channels = pixels.channels();
    let src = pixels.as_slice();
    let mut dst = vec![0u8; dst_w * dst_h * channels];

    match (channels, clockwise_degrees) {
        (1, 90) => {
            for dy in 0..dst_h {
                let dst_row = dy * dst_w;
                for dx in 0..dst_w {
                    dst[dst_row + dx] = src[(src_h - 1 - dx) * src_w + dy];
                }
            }
        }
        (1, 180) => {
            for dy in 0..dst_h {
                let dst_row = dy * dst_w;
                let src_row = (src_h - 1 - dy) * src_w;
                for dx in 0..dst_w {
                    dst[dst_row + dx] = src[src_row + (src_w - 1 - dx)];
                }
            }
        }
        (1, 270) => {
            for dy in 0..dst_h {
                let dst_row = dy * dst_w;
                let sx = src_w - 1 - dy;
                for dx in 0..dst_w {
                    dst[dst_row + dx] = src[dx * src_w + sx];
                }
            }
        }
        (3, 90) => {
            for dy in 0..dst_h {
                let dst_row = dy * dst_w * 3;
                let sx3 = dy * 3;
                for dx in 0..dst_w {
                    let s = (src_h - 1 - dx) * src_w * 3 + sx3;
                    let d = dst_row + dx * 3;
                    dst[d..d + 3].copy_from_slice(&src[s..s + 3]);
                }
            }
        }
        (3, 180) => {
            for dy in 0..dst_h {
                let dst_row = dy * dst_w * 3;
                let src_row = (src_h - 1 - dy) * src_w * 3;
                for dx in 0..dst_w {
                    let s = src_row + (src_w - 1 - dx) * 3;
                    let d = dst_row + dx * 3;
                    dst[d..d + 3].copy_from_slice(&src[s..s + 3]);
                }
            }
        }
        (3, 270) => {
            for dy in 0..dst_h {
                let dst_row = dy * dst_w * 3;
                let sx3 = (src_w - 1 - dy) * 3;
                for dx in 0..dst_w {
                    let s = dx * src_w * 3 + sx3;
                    let d = dst_row + dx * 3;
                    dst[d..d + 3].copy_from_slice(&src[s..s + 3]);
                }
            }
        }
        _ => return None,
    }

    let out_pixels = match pixels {
        Pixels::Gray(_) => Pixels::Gray(dst),
        Pixels::Rgb(_) => Pixels::Rgb(dst),
    };
    Some((dst_w, dst_h, out_pixels))
}

fn border_fill(src_w: usize, src_h: usize, pixels: &Pixels) -> [u8; 3] {
    let channels = pixels.channels();
    let src = pixels.as_slice();
    let step_x = (src_w / 32).max(1);
    let step_y = (src_h / 32).max(1);
    let mut fill = [255u8; 3];
    for c in 0..channels {
        let mut samples = Vec::new();
        for x in (0..src_w).step_by(step_x) {
            samples.push(src[x * channels + c]);
            samples.push(src[((src_h - 1) * src_w + x) * channels + c]);
        }
        for y in (0..src_h).step_by(step_y) {
            samples.push(src[(y * src_w) * channels + c]);
            samples.push(src[(y * src_w + src_w - 1) * channels + c]);
        }
        samples.sort_unstable();
        if !samples.is_empty() {
            fill[c] = samples[samples.len() / 2];
        }
    }
    fill
}

fn rotate_pixels_bilinear(
    src_w: usize,
    src_h: usize,
    pixels: &Pixels,
    dst_w: usize,
    dst_h: usize,
    [a, b, c, d, e, f]: Affine,
) -> Pixels {
    let channels = pixels.channels();
    let src = pixels.as_slice();
    let src_stride = src_w * channels;
    let fill = border_fill(src_w, src_h, pixels);
    let mut dst = vec![0u8; dst_w * dst_h * channels];
    let w_f = src_w as f64;
    let h_f = src_h as f64;
    let max_x = src_w - 1;
    let max_y = src_h - 1;

    for dy in 0..dst_h {
        let py = dy as f64 + 0.5;
        let row_sx0 = c * py + e;
        let row_sy0 = d * py + f;
        let dst_row = dy * dst_w * channels;
        for dx in 0..dst_w {
            let px = dx as f64 + 0.5;
            let sx = a * px + row_sx0;
            let sy = b * px + row_sy0;
            let out_idx = dst_row + dx * channels;
            if sx < 0.0 || sy < 0.0 || sx >= w_f || sy >= h_f {
                dst[out_idx..out_idx + channels].copy_from_slice(&fill[..channels]);
                continue;
            }
            let u = (sx - 0.5).clamp(0.0, max_x as f64);
            let v = (sy - 0.5).clamp(0.0, max_y as f64);
            let x0 = u.floor() as usize;
            let y0 = v.floor() as usize;
            let x1 = (x0 + 1).min(max_x);
            let y1 = (y0 + 1).min(max_y);
            let fx = u - x0 as f64;
            let fy = v - y0 as f64;
            let r0 = y0 * src_stride;
            let r1 = y1 * src_stride;
            for ch in 0..channels {
                let i00 = f64::from(src[r0 + x0 * channels + ch]);
                let i10 = f64::from(src[r0 + x1 * channels + ch]);
                let i01 = f64::from(src[r1 + x0 * channels + ch]);
                let i11 = f64::from(src[r1 + x1 * channels + ch]);
                let top = i00 + (i10 - i00) * fx;
                let bot = i01 + (i11 - i01) * fx;
                dst[out_idx + ch] = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    match pixels {
        Pixels::Gray(_) => Pixels::Gray(dst),
        Pixels::Rgb(_) => Pixels::Rgb(dst),
    }
}

#[test]
fn rules_are_erased_and_characters_stay() {
    let (width, height) = (400, 300);
    let mut data = vec![240u8; width * height];
    for x in 20..380 {
        data[50 * width + x] = 10; // rule
        data[51 * width + x] = 150; // its soft edge
    }
    for y in 20..280 {
        data[y * width + 60] = 10;
    }
    let stem = |data: &[u8]| (100..130).all(|y| data[y * width + 100] == 10);
    for y in 100..130 {
        data[y * width + 100] = 10;
    }
    let mut raster = OcrRaster::from_rgb(width, height, vec![]);
    raster.pixels = Pixels::Gray(data);
    let clean = raster.without_rules(150.).unwrap();
    let left = clean.pixels.as_slice();
    assert!(stem(left));
    assert_eq!(left.iter().filter(|&&v| v != 240).count(), 30);

    raster.pixels = Pixels::Gray(vec![240; width * height]);
    assert!(raster.without_rules(150.).is_none());
}

#[test]
fn deskewed_respects_tesseract_dimension_and_pixel_caps() {
    let mut wide = OcrRaster::from_rgb(32_767, 1_300, vec![]);
    wide.pixels = Pixels::Gray(vec![255u8; 32_767 * 1_300]);
    let (straight_wide, wide_scale) = wide.deskewed(2.5).expect("bounded wide deskew");
    assert!(
        straight_wide.width <= 32_767 && straight_wide.height <= 32_767,
        "exceeded i16::MAX: {}x{}",
        straight_wide.width,
        straight_wide.height
    );
    assert!(
        straight_wide.width * straight_wide.height <= 45_000_000,
        "exceeded 45M pixels: {}",
        straight_wide.width * straight_wide.height
    );
    assert!(wide_scale < 1.0);

    let mut dpi600 = OcrRaster::from_rgb(5_100, 6_600, vec![]);
    dpi600.pixels = Pixels::Gray(vec![255u8; 5_100 * 6_600]);
    let (straight_600, scale_600) = dpi600.deskewed(12.0).expect("bounded 600 DPI deskew");
    assert!(
        straight_600.width * straight_600.height <= 45_000_000,
        "600 DPI 12-deg deskew exceeded 45M pixels: {}x{} = {}",
        straight_600.width,
        straight_600.height,
        straight_600.width * straight_600.height
    );
    assert!(scale_600 < 1.0);
    let inv = straight_600.preprocess_inverse.expect("preprocess_inverse");
    let cx = inv[0] * (straight_600.width as f64 * 0.5)
        + inv[2] * (straight_600.height as f64 * 0.5)
        + inv[4];
    let cy = inv[1] * (straight_600.width as f64 * 0.5)
        + inv[3] * (straight_600.height as f64 * 0.5)
        + inv[5];
    assert!((cx - 2_550.0).abs() < 1e-6 && (cy - 3_300.0).abs() < 1e-6);

    // Verify WASM 20M pixel cap through `deskewed_with_limits`.
    let (straight_wasm, wasm_scale) = dpi600
        .deskewed_with_limits(12.0, MAX_DESKEW_DIMENSION_PX, 20_000_000)
        .expect("bounded WASM 20M deskew");
    assert!(straight_wasm.width * straight_wasm.height <= 20_000_000);
    assert!(wasm_scale < scale_600);
}
