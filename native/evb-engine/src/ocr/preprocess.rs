//! Direct typed OCR preprocessing over `evb_scan_cleanup::ocr`, preserving
//! dimension-change and failure fallback diagnostics.
use super::{
    raster::{OcrRaster, Pixels},
    OcrDiagnostic, OcrDiagnosticCode, OcrDiagnosticSeverity, OcrPreprocessingMode,
};
use evb_scan_cleanup::ocr::{preprocess_ocr_rgb, OcrCleanupMode, OcrPreprocessPixels};

/// Preprocesses `raw` in memory via `evb_scan_cleanup::ocr::preprocess_ocr_rgb`,
/// falling back to `raw` with the exact diagnostic when cleanup fails or alters
/// raster dimensions.
pub(crate) fn preprocess_raster(
    raw: OcrRaster,
    page_number: u32,
    dpi: f64,
    mode: OcrPreprocessingMode,
) -> OcrRaster {
    let raw_w = raw.width;
    let raw_h = raw.height;
    let cleanup_mode = match mode {
        OcrPreprocessingMode::Off => OcrCleanupMode::PolarityOnly,
        OcrPreprocessingMode::Clean => OcrCleanupMode::Clean,
    };

    let output = match &raw.pixels {
        Pixels::Rgb(rgb) => preprocess_ocr_rgb(raw_w, raw_h, rgb, dpi, cleanup_mode),
        Pixels::Gray(gray) => {
            let mut rgb = Vec::with_capacity(gray.len() * 3);
            for &v in gray {
                rgb.extend_from_slice(&[v, v, v]);
            }
            preprocess_ocr_rgb(raw_w, raw_h, &rgb, dpi, cleanup_mode)
        }
    };

    let output = match output {
        Ok(output) => output,
        Err(error) => {
            let mut fallback = raw;
            fallback.diagnostic = Some(OcrDiagnostic {
                code: OcrDiagnosticCode::PreprocessingFailed,
                severity: OcrDiagnosticSeverity::Warning,
                page_number: Some(page_number),
                message: format!("OCR preprocessing failed; using raw page render: {error}"),
            });
            return fallback;
        }
    };

    if output.width != raw_w || output.height != raw_h {
        let mut fallback = raw;
        fallback.diagnostic = Some(OcrDiagnostic {
            code: OcrDiagnosticCode::PreprocessingGeometryChanged,
            severity: OcrDiagnosticSeverity::Warning,
            page_number: Some(page_number),
            message: format!(
                "Preprocessing changed image dimensions from {raw_w}x{raw_h} to {}x{}; used raw render to preserve alignment",
                output.width, output.height
            ),
        });
        return fallback;
    }

    let pixels = match output.pixels {
        OcrPreprocessPixels::Gray(data) => Pixels::Gray(data),
        OcrPreprocessPixels::Rgb(data) => Pixels::Rgb(data),
    };

    OcrRaster {
        width: output.width,
        height: output.height,
        pixels,
        rendered_width_px: None,
        rendered_height_px: None,
        preprocess_inverse: output.inverse_transform,
        diagnostic: None,
    }
}
