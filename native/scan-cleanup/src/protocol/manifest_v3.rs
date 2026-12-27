use crate::CleanupOptions;
use evb_native_support::{NativeError, NativeErrorCode};
use scan_primitives::Point;
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 3;

/// Optional diagnostic geometry for a non-straight page seam. The existing
/// cutter and page polygons remain the rendering contract; consumers that do
/// not know about this additive field continue to cut at `cutterXPx`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitSeamPolyline {
    pub points: Vec<Point>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentSideConfidence {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentDiagnosticRect {
    pub x_px: usize,
    pub y_px: usize,
    pub width_px: usize,
    pub height_px: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentTextMaskSummary {
    pub analysis_width_px: usize,
    pub analysis_height_px: usize,
    pub ink_pixels: usize,
    pub line_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ContentDiagnosticRect>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContentTrimSide {
    Left,
    Top,
    Right,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentBlockEvidence {
    pub bounds: ContentDiagnosticRect,
    pub picture_mask_overlap_pixels: usize,
    pub heading_evidence: bool,
    pub grayscale_evidence: bool,
    #[serde(default)]
    pub text_evidence: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentAcceptedTrim {
    pub side: ContentTrimSide,
    pub iteration: usize,
    pub score: f64,
    pub threshold: f64,
    pub content_distance_sum: f64,
    pub garbage_distance_sum: f64,
    pub removed_blocks: Vec<ContentBlockEvidence>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentDiagnostics {
    pub side_confidence: ContentSideConfidence,
    pub text_mask: ContentTextMaskSummary,
    /// Exact analysis-space detector box after every post-trim writer. Export
    /// maps this box through source-pixel support and margin transforms; it is
    /// not the final output crop rectangle. Absent means no detected crop box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shipped_bounds: Option<ContentDiagnosticRect>,
    /// Analysis-space extent that votes for matched page size: `shipped_bounds`
    /// minus likely acquisition-edge, outer-frame, or loose-dust surplus (never
    /// trims exported pixels). Absent when equal to `shipped_bounds` or unknown
    /// (treat `shipped_bounds` as size-voting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_voting_bounds: Option<ContentDiagnosticRect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted_trims: Vec<ContentAcceptedTrim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_blocks: Vec<ContentBlockEvidence>,
}

pub use crate::domain::geometry::CanvasScope;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// The one rectangle and pixel grid every matched output of this document is
/// normalized onto. The owning process measures it from the source page
/// geometry so a preview and the final run place their pages identically.
pub struct DocumentCanvas {
    pub width_points: f64,
    pub height_points: f64,
    pub width_px: usize,
    pub height_px: usize,
}

impl DocumentCanvas {
    /// Pixels per inch of the grid used to measure placement on this paper.
    pub fn dpi(&self) -> f64 {
        self.width_px as f64 / self.width_points * 72.0
    }

    /// Sample the sheet at most as finely as the admitted document grid.
    /// A small scan may have a much higher DPI than fits on a whole sheet.
    /// Its intrinsic samples stay independent of these placement coordinates.
    pub fn at_dpi(self, dpi: f64) -> Self {
        Self {
            width_px: ((self.width_points / 72.0 * dpi).round() as usize).clamp(1, self.width_px),
            height_px: ((self.height_points / 72.0 * dpi).round() as usize)
                .clamp(1, self.height_px),
            ..self
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailPixelRect {
    pub x_px: f64,
    pub y_px: f64,
    pub width_px: f64,
    pub height_px: f64,
}

impl DetailPixelRect {
    pub fn as_rect(&self) -> scan_primitives::Rect {
        scan_primitives::Rect::new(self.x_px, self.y_px, self.width_px, self.height_px)
    }
}

/// Where a detail render's crop sits in the page it refines.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailRenderGeometry {
    pub source_crop: DetailPixelRect,
    pub full_source_width_px: usize,
    pub full_source_height_px: usize,
    pub scale: f64,
    pub render_region: DetailPixelRect,
    pub sampled_region: DetailPixelRect,
}

pub(crate) fn validate_document_canvas(canvas: Option<DocumentCanvas>) -> Result<(), NativeError> {
    if canvas.is_some_and(|canvas| {
        !canvas.width_points.is_finite()
            || canvas.width_points <= 0.0
            || !canvas.height_points.is_finite()
            || canvas.height_points <= 0.0
            || canvas.width_px == 0
            || canvas.height_px == 0
    }) {
        return Err(invalid(
            "Document canvas dimensions must be positive finite points and pixels",
        ));
    }
    Ok(())
}

/// The admission every page's options pass: native raster guardrails, the
/// options' own invariants, and a render crop only where a preview render can
/// honor it.
pub(crate) fn validate_page_options(
    options: &CleanupOptions,
    source_page_index: usize,
    preview_render: bool,
) -> Result<(), NativeError> {
    let page_number = source_page_index.saturating_add(1);
    if options.max_pixels > crate::DEFAULT_MAX_PIXELS
        || options.max_dimension > crate::DEFAULT_MAX_DIMENSION
    {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            format!("Page {page_number} raster guardrails exceed the native admission limits"),
        ));
    }
    options
        .validate()
        .map_err(|error| invalid(format!("Page {page_number}: {error}")))?;
    if options.render_crop.is_some() && !preview_render {
        return Err(invalid("Render crop is supported only by preview renders"));
    }
    if options.render_crop.is_some() && options.match_page_size {
        return Err(invalid(
            "Render crop cannot be combined with matched page-size output",
        ));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_canvas_can_keep_points_without_upscaling_continuous_tone_pixels() {
        let canvas = DocumentCanvas {
            width_points: 612.0,
            height_points: 792.0,
            width_px: 2_550,
            height_px: 3_300,
        };
        let at_source_dpi = canvas.at_dpi(100.0);
        assert_eq!(at_source_dpi.width_px, 850);
        assert_eq!(at_source_dpi.height_px, 1_100);
        assert_eq!(at_source_dpi.width_points, 612.0);
        assert_eq!(at_source_dpi.height_points, 792.0);
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct SplitGeometryResult {
        cutter_x_px: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        split_seam: Option<SplitSeamPolyline>,
    }

    #[test]
    fn optional_split_seam_is_omitted_when_absent_and_additive_when_present() {
        let straight = serde_json::to_value(SplitGeometryResult {
            cutter_x_px: Some(120.0),
            split_seam: None,
        })
        .unwrap();
        assert_eq!(straight, serde_json::json!({"cutterXPx": 120.0}));

        let curved = serde_json::to_value(SplitGeometryResult {
            cutter_x_px: Some(120.0),
            split_seam: Some(SplitSeamPolyline {
                points: vec![Point::new(119.0, 0.5), Point::new(121.0, 9.5)],
            }),
        })
        .unwrap();
        assert_eq!(curved["splitSeam"]["points"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn page_options_validation_enforces_guardrails_and_preview_only_render_crop() {
        let oversized = CleanupOptions {
            max_pixels: crate::DEFAULT_MAX_PIXELS + 1,
            ..CleanupOptions::default()
        };
        let error = validate_page_options(&oversized, 0, true).unwrap_err();
        assert_eq!(error.code, NativeErrorCode::TooLarge);
        assert!(error.message.contains("raster guardrails"));

        let mut cropped = CleanupOptions {
            match_page_size: false,
            render_crop: Some(crate::NormalizedRect {
                x: 0.25,
                y: 0.2,
                width: 0.5,
                height: 0.4,
                rotation: crate::OrthogonalRotation::None,
            }),
            ..CleanupOptions::default()
        };
        validate_page_options(&cropped, 0, true).unwrap();
        assert!(validate_page_options(&cropped, 0, false)
            .unwrap_err()
            .message
            .contains("preview"));
        cropped.match_page_size = true;
        assert!(validate_page_options(&cropped, 0, true)
            .unwrap_err()
            .message
            .contains("matched page-size"));
    }
}
