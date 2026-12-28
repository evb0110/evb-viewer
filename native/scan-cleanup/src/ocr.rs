//! Direct typed OCR preprocessing over `evb-scan-cleanup`'s page rendering
//! internals, without JSON serialization, PNM re-encoding, or binary framing.
use crate::domain::options::{CleanupOptions, LayoutMode, MarginsMm};
use crate::engine::page_workflow::{
    finish_page, render_page, DetailSourceRasters, OutputPlane, OutputPlanes, PageRaster,
    PageRasterSource, PageRenderRequest, PlanePixels, PlaneRole, PlaneSink,
};
use crate::engine::staged_input::invalid;
use crate::io::raster::DecodedRaster;
use crate::protocol::manifest_v3::CanvasScope;
use evb_native_support::NativeError;
use scan_primitives::{GrayImage, RgbImage};
use std::{error::Error, sync::atomic::AtomicBool};

const MIN_INVERSE_DETERMINANT: f64 = 1e-12;
static NEVER_CANCELED: AtomicBool = AtomicBool::new(false);

/// How `evb-scan-cleanup` prepares a rendered OCR page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcrCleanupMode {
    /// Normalizes inverted/light-on-dark polarity while leaving normal scans
    /// unrotated on the gray passthrough fast path.
    PolarityOnly,
    /// Full OCR scan cleanup with pinned reproducible options.
    Clean,
}

/// Tightly packed preprocessed pixels returned to OCR recognition.
#[derive(Debug)]
pub enum OcrPreprocessPixels {
    Gray(Vec<u8>),
    Rgb(Vec<u8>),
}

/// Typed result of preprocessing one OCR page raster.
#[derive(Debug)]
pub struct OcrPreprocessOutput {
    pub width: usize,
    pub height: usize,
    pub pixels: OcrPreprocessPixels,
    /// `[a, b, c, d, e, f]` mapping preprocessed pixels back to the rendered
    /// page (`x' = a x + c y + e`, `y' = b x + d y + f`, y down).
    pub inverse_transform: Option<[f64; 6]>,
}

/// Pinned OCR cleanup options matching `createOcrScanCleanupOptions`.
pub fn ocr_cleanup_options(mode: OcrCleanupMode, dpi: f64) -> CleanupOptions {
    let options = match mode {
        OcrCleanupMode::Clean => CleanupOptions {
            dpi,
            source_dpi: Some(dpi),
            requested_render_dpi: Some(dpi),
            ocr_mode: true,
            ..CleanupOptions::default()
        },
        OcrCleanupMode::PolarityOnly => CleanupOptions {
            dpi,
            source_dpi: Some(dpi),
            requested_render_dpi: Some(dpi),
            ocr_mode: true,
            ocr_polarity_only: true,
            normalize_illumination: false,
            despeckle: false,
            layout: LayoutMode::Single,
            crop_content: false,
            match_page_size: false,
            margins_mm: Some(MarginsMm {
                left_mm: 0.0,
                top_mm: 0.0,
                right_mm: 0.0,
                bottom_mm: 0.0,
            }),
            ..CleanupOptions::default()
        },
    };
    if mode == OcrCleanupMode::PolarityOnly {
        debug_assert!(options.is_pinned_ocr_polarity_only());
    }
    options
}

struct InMemoryRgbSource<'a> {
    width: usize,
    height: usize,
    rgb: &'a [u8],
}

impl InMemoryRgbSource<'_> {
    fn to_gray(&self) -> Result<GrayImage, NativeError> {
        let count = self
            .width
            .checked_mul(self.height)
            .ok_or_else(|| invalid("OCR raster dimensions overflow"))?;
        let mut gray = vec![0u8; count];
        for (dst, px) in gray.iter_mut().zip(self.rgb.chunks_exact(3)) {
            *dst = ((77 * u32::from(px[0]) + 150 * u32::from(px[1]) + 29 * u32::from(px[2]) + 128)
                >> 8) as u8;
        }
        GrayImage::from_vec(self.width, self.height, self.width, gray)
            .ok_or_else(|| invalid("Invalid OCR grayscale raster dimensions"))
    }
}

impl PageRasterSource for InMemoryRgbSource<'_> {
    fn has(&self, raster: PageRaster) -> bool {
        matches!(raster, PageRaster::Input)
    }

    fn analysis_is_input(&self) -> bool {
        false
    }

    fn input_is_ppm(&self) -> bool {
        true
    }

    fn input_may_have_chroma(&self, _options: &CleanupOptions) -> Result<bool, NativeError> {
        Ok(true)
    }

    fn read_image(
        &self,
        raster: PageRaster,
        _options: &CleanupOptions,
    ) -> Result<DecodedRaster, NativeError> {
        if raster != PageRaster::Input {
            return Err(invalid(format!("OCR preprocess has no {raster:?} raster")));
        }
        let gray = self.to_gray()?;
        let rgb = RgbImage::from_vec(self.width, self.height, self.rgb.to_vec())
            .ok_or_else(|| invalid("Invalid OCR RGB raster dimensions"))?;
        Ok(DecodedRaster { gray, rgb })
    }

    fn read_gray(
        &self,
        raster: PageRaster,
        _options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError> {
        if raster != PageRaster::Input {
            return Err(invalid(format!("OCR preprocess has no {raster:?} raster")));
        }
        self.to_gray()
    }

    fn read_foreground_selection(
        &self,
        raster: PageRaster,
        _options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError> {
        Err(invalid(format!("OCR preprocess has no {raster:?} raster")))
    }

    fn read_detail_sources(
        &self,
        _options: &CleanupOptions,
    ) -> Result<DetailSourceRasters, NativeError> {
        Err(invalid("OCR preprocess has no detail render sources"))
    }
}

struct CompositeSink {
    width: usize,
    height: usize,
    pixels: Option<OcrPreprocessPixels>,
}

impl PlaneSink for CompositeSink {
    fn publish(&mut self, plane: &OutputPlane<'_>) -> Result<(), String> {
        if plane.role != PlaneRole::Composite {
            return Ok(());
        }
        match &plane.pixels {
            PlanePixels::Gray(img) => {
                let (w, h) = (img.width(), img.height());
                let packed = if img.stride() == w {
                    img.data().to_vec()
                } else {
                    let mut out = Vec::with_capacity(w * h);
                    for y in 0..h {
                        out.extend_from_slice(img.row(y));
                    }
                    out
                };
                self.width = w;
                self.height = h;
                self.pixels = Some(OcrPreprocessPixels::Gray(packed));
            }
            PlanePixels::Rgb(img) => {
                self.width = img.width();
                self.height = img.height();
                self.pixels = Some(OcrPreprocessPixels::Rgb(img.data().to_vec()));
            }
            PlanePixels::Bilevel(img) => {
                let (w, h) = (img.width(), img.height());
                let mut gray = vec![255u8; w * h];
                for y in 0..h {
                    let row_offset = y * w;
                    for (word_idx, &word) in img.row_words(y).iter().enumerate() {
                        if word == 0 {
                            continue;
                        }
                        let base_x = word_idx * 32;
                        let mut bits = word;
                        while bits != 0 {
                            let bit = bits.leading_zeros() as usize;
                            let x = base_x + bit;
                            if x < w {
                                gray[row_offset + x] = 0;
                            }
                            bits &= !(1u32 << (31 - bit));
                        }
                    }
                }
                self.width = w;
                self.height = h;
                self.pixels = Some(OcrPreprocessPixels::Gray(gray));
            }
        }
        Ok(())
    }

    fn discard(&mut self, role: PlaneRole) {
        if role == PlaneRole::Composite {
            self.pixels = None;
        }
    }
}

/// Check the raw page before cleanup can erase faint marks. Return ownership
/// of its pixels so the recognizer needs no second full-size buffer.
pub fn classify_ocr_paper(
    width: usize,
    height: usize,
    pixels: Vec<u8>,
) -> Result<(Vec<u8>, bool), NativeError> {
    let raw = RgbImage::from_vec(width, height, pixels)
        .ok_or_else(|| invalid("Invalid OCR RGB dimensions"))?;
    let gray = InMemoryRgbSource {
        width,
        height,
        rgb: raw.data(),
    }
    .to_gray()?;
    let blank = width >= 8
        && height >= 8
        && crate::mode_select::is_blank_scan_candidate(&gray, Some(&raw))
        && !crate::coherent_edges::has_unexplained_source_mark(&gray, None);
    Ok((raw.into_data(), blank))
}

#[test]
fn a_faint_folio_in_the_margin_is_not_empty_paper() {
    let (mut rgb, empty) = classify_ocr_paper(3200, 400, vec![255; 3200 * 400 * 3]).unwrap();
    assert!(empty);
    for y in 10..15 {
        let start = (y * 3200 + 1580) * 3;
        rgb[start..start + 6].fill(235);
    }
    assert!(!classify_ocr_paper(3200, 400, rgb).unwrap().1);
}

/// Preprocesses one rendered RGB page raster directly in memory.
pub fn preprocess_ocr_rgb(
    width: usize,
    height: usize,
    rgb: &[u8],
    dpi: f64,
    mode: OcrCleanupMode,
) -> Result<OcrPreprocessOutput, Box<dyn Error>> {
    if width == 0
        || height == 0
        || width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len())
    {
        return Err(invalid("Invalid OCR RGB input dimensions or buffer length").into());
    }

    let options = ocr_cleanup_options(mode, dpi);
    let source = InMemoryRgbSource { width, height, rgb };
    let rendered = render_page(
        &source,
        PageRenderRequest {
            options: &options,
            source_page_index: 0,
            analysis_dpi: None,
            document_prior: None,
            detail_render_plan: None,
            canvas_scope: CanvasScope::Page,
            final_render: false,
            layer_destinations: false,
            tone_alpha_destination: false,
            page_ink_consistency: None,
        },
        &NEVER_CANCELED,
    )?;

    let output_count = rendered.outputs.len();
    let finished = finish_page(
        rendered,
        false,
        None,
        vec![OutputPlanes::default(); output_count],
    )?;
    if finished.outputs.len() != 1 {
        return Err(invalid("OCR preprocessing produced no usable single composite output").into());
    }
    let mut output = finished.outputs.into_iter().next().unwrap();

    let inverse_transform = match output.result.metadata.inverse_transform {
        None if output.result.metadata.skew_applied => {
            return Err(invalid(
                "OCR preprocessing applied deskew without inverse transform metadata",
            )
            .into());
        }
        None => None,
        Some(affine) => {
            let [r0, r1, r2] = affine.matrix;
            let all_finite = r0
                .iter()
                .chain(r1.iter())
                .chain(r2.iter())
                .all(|v| v.is_finite());
            let det = r0[0] * r1[1] - r0[1] * r1[0];
            if !all_finite
                || r2 != [0.0, 0.0, 1.0]
                || !det.is_finite()
                || det.abs() <= MIN_INVERSE_DETERMINANT
            {
                return Err(invalid(
                    "OCR preprocessing inverse transform is not a finite, invertible affine matrix",
                )
                .into());
            }
            Some([r0[0], r1[0], r0[1], r1[1], r0[2], r1[2]])
        }
    };

    let mut sink = CompositeSink {
        width: 0,
        height: 0,
        pixels: None,
    };
    output.publish(&mut sink)?;
    let pixels = sink
        .pixels
        .ok_or_else(|| invalid("OCR preprocessing produced no usable composite image"))?;
    if sink.width == 0 || sink.height == 0 {
        return Err(invalid("OCR preprocessing produced an empty image").into());
    }

    Ok(OcrPreprocessOutput {
        width: sink.width,
        height: sink.height,
        pixels,
        inverse_transform,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polarity_only_dark_price_keeps_its_detached_decimal_not_dust() {
        const W: usize = 256;
        const H: usize = 256;
        let mut rgb = vec![24u8; W * H * 3];
        {
            let mut paint =
                |x: usize, y: usize| rgb[(y * W + x) * 3..(y * W + x + 1) * 3].fill(220);
            let one = [
                "00100", "01100", "00100", "00100", "00100", "00100", "01110",
            ];
            let nine = [
                "01110", "11011", "11011", "01111", "00011", "00011", "01110",
            ];
            let five = [
                "11111", "11000", "11000", "11110", "00011", "00011", "11110",
            ];
            for (left, digit) in [(32, one), (58, nine), (92, nine), (118, five), (220, one)] {
                for (row, line) in digit.iter().enumerate() {
                    for (column, value) in line.bytes().enumerate() {
                        if value == b'1' {
                            for dy in 0..4 {
                                for dx in 0..4 {
                                    paint(left + column * 4 + dx, 100 + row * 4 + dy);
                                }
                            }
                        }
                    }
                }
            }
            // 3×3 printed decimal: all pixels exceed the highlight threshold,
            // but the detached component is below the old 24-pixel area floor.
            for y in 124..127 {
                for x in 82..85 {
                    paint(x, y);
                }
            }
            // Same-size remote/off-row dust, one-sided same-row dust, and a far
            // bracket between unrelated text islands.
            for (left, top) in [(82, 30), (8, 124), (180, 124)] {
                for y in top..top + 3 {
                    for x in left..left + 3 {
                        paint(x, y);
                    }
                }
            }
            paint(88, 125);
        }
        let read = |rgb: &[u8]| {
            let out = preprocess_ocr_rgb(W, H, rgb, 300., OcrCleanupMode::PolarityOnly).unwrap();
            assert_eq!((out.width, out.height), (W, H));
            assert!(out
                .inverse_transform
                .is_none_or(|m| m == [1., 0., 0., 1., 0., 0.]));
            let OcrPreprocessPixels::Gray(pixels) = out.pixels else {
                panic!("OCR grayscale raster required")
            };
            assert_eq!(pixels.len(), W * H);
            pixels
        };
        let dark = read(&rgb);
        assert_eq!(
            dark[100 * W + 58 + 8],
            0,
            "otherwise this is not the admitted bright text cover"
        );
        assert_eq!(dark[8 * W + 8], 255, "paper stayed dark");
        for y in 124..127 {
            for x in 82..85 {
                assert_eq!(dark[y * W + x], 0, "decimal raster pixel {x},{y} erased");
            }
        }
        for (left, top) in [(82, 30), (8, 124), (180, 124)] {
            for y in top..top + 3 {
                for x in left..left + 3 {
                    assert_eq!(dark[y * W + x], 255);
                }
            }
        }
        assert_eq!(dark[125 * W + 88], 255);
        let light: Vec<u8> = rgb.iter().map(|&v| 255 - v).collect();
        let expected: Vec<u8> = light.chunks_exact(3).map(|px| px[0]).collect();
        assert_eq!(
            read(&light),
            expected,
            "ordinary light-polarity Off must be byte-identical"
        );
        let gray = InMemoryRgbSource {
            width: W,
            height: H,
            rgb: &rgb,
        }
        .to_gray()
        .unwrap();
        assert!(
            !crate::bw::dark_background_ocr_mask(&gray)
                .unwrap()
                .get(82, 124),
            "the Clean detector must retain its existing behavior"
        );
    }

    #[test]
    fn grain_between_bright_letters_on_a_dark_page_is_not_kept_as_dots() {
        const W: usize = 512;
        const H: usize = 256;
        let is_letter = |x: usize, y: usize| {
            (100..140).contains(&y) && (40..480).contains(&x) && (x - 40) % 40 < 12
        };
        // Specks of 2 x 2 px all over the page, clear of the letters.
        let is_speck = |x: usize, y: usize| {
            x % 10 < 2
                && y % 10 < 2
                && !(x.saturating_sub(3)..x + 4)
                    .any(|x| (y.saturating_sub(3)..y + 4).any(|y| is_letter(x, y)))
        };
        let mut rgb = vec![24u8; W * H * 3];
        for y in 0..H {
            for x in 0..W {
                if is_letter(x, y) || is_speck(x, y) {
                    rgb[(y * W + x) * 3..(y * W + x + 1) * 3].fill(220);
                }
            }
        }
        let out = preprocess_ocr_rgb(W, H, &rgb, 300., OcrCleanupMode::PolarityOnly).unwrap();
        let OcrPreprocessPixels::Gray(pixels) = out.pixels else {
            panic!("OCR grayscale raster required")
        };
        assert_eq!(pixels[120 * W + 45], 0, "the letters are read as ink");
        let kept = (0..H)
            .flat_map(|y| (0..W).map(move |x| (x, y)))
            .filter(|&(x, y)| is_speck(x, y) && pixels[y * W + x] != 255)
            .count();
        assert_eq!(kept, 0, "grain was kept beside the letters");
    }
}
