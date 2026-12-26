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

/// Returns `true` only when the raw rendered RGB page pixels are proven blank
/// by scan-cleanup's calibrated luminance, tonal, edge, and chroma detector.
/// Evaluates the raw page before illumination normalization so genuine empty
/// pages are separated from pages with faint print, drawings, or marks.
pub fn is_blank_ocr_rgb(width: usize, height: usize, rgb: &[u8], dpi: f64) -> bool {
    const ANALYSIS_DPI_CEILING: f64 = 150.0;
    if width == 0
        || height == 0
        || width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len())
    {
        return false;
    }
    let source = InMemoryRgbSource { width, height, rgb };
    let Ok(gray) = source.to_gray() else {
        return false;
    };
    let effective_dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        300.0
    };
    let analysis =
        crate::engine::prepare::build_analysis_level(&gray, effective_dpi, ANALYSIS_DPI_CEILING);
    let color_has_chroma = rgb
        .chunks_exact(3)
        .any(|px| px[0] != px[1] || px[1] != px[2]);
    let analysis_rgb = if color_has_chroma {
        RgbImage::from_vec(width, height, rgb.to_vec()).map(|full| {
            full.resample_to_dimensions(analysis.image.width(), analysis.image.height())
        })
    } else {
        None
    };
    crate::mode_select::is_blank_scan_candidate(&analysis.image, analysis_rgb.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_blank_ocr_rgb_detects_blank_pages_and_rejects_marks_or_text() {
        let (w, h) = (320, 440);
        let white = vec![255u8; w * h * 3];
        assert!(is_blank_ocr_rgb(w, h, &white, 150.0));

        // Uniform warm paper flyleaf with gentle illumination gradient is still blank.
        let mut paper = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let shade = ((x + y) % 8 == 0) as u8;
                paper.extend_from_slice(&[246 - shade, 242 - shade, 234 - shade]);
            }
        }
        assert!(is_blank_ocr_rgb(w, h, &paper, 150.0));

        // A page with dark strokes / text-like marks is NOT blank.
        let mut with_strokes = white.clone();
        for y in 120..180 {
            for x in 60..260 {
                if (x / 6) % 2 == 0 && (y / 14) % 2 == 0 {
                    let idx = (y * w + x) * 3;
                    with_strokes[idx..idx + 3].copy_from_slice(&[30, 30, 30]);
                }
            }
        }
        assert!(!is_blank_ocr_rgb(w, h, &with_strokes, 150.0));

        // A page with a colored mark / stamp on white paper is NOT blank.
        let mut with_color = white;
        for y in 180..230 {
            for x in 120..200 {
                let idx = (y * w + x) * 3;
                with_color[idx..idx + 3].copy_from_slice(&[210, 40, 40]);
            }
        }
        assert!(!is_blank_ocr_rgb(w, h, &with_color, 150.0));

        // Invalid dimensions fail safe (not blank).
        assert!(!is_blank_ocr_rgb(0, 0, &[], 150.0));
        assert!(!is_blank_ocr_rgb(10, 10, &[255; 3], 150.0));
    }
}
