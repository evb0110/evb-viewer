//! Page decoding, analysis, rendering, and output publication.
use crate::cache::{PageCache, StageCacheKey};
use crate::clock::Instant;
use crate::engine::output_geometry::*;
use crate::engine::page_statistics::trusted_selection_is_incomplete;
use crate::engine::render::{
    analyze_page_with_color_and_document_prior_cached_cancellable,
    clean_detail_page_with_color_cancellable, clean_page_with_color_and_document_prior_cached,
    may_fail_closed_blank, ocr_polarity_only_passthrough_result, CanonicalAnalysisPlane,
    CleanupMetadata, CleanupResult, DetailRenderSources, LayeredForegroundKind, MixedLayers,
    PageCleanupResult,
};
use crate::engine::render::{quantize_decimal, CleanupWarningEvent};
use crate::engine::staged_input::invalid;
#[cfg(test)]
use crate::engine::staged_input::map_raster_error;
use crate::ink_consistency::PageInkConsistencyContext;
use crate::io::{pbm, png, raster};
#[cfg(test)]
use crate::protocol::manifest_v3::Page;
use crate::protocol::{
    manifest_v3::{CanvasScope, DetailRenderGeometry, DocumentCanvas},
    progress::PageStageTimings,
};
use crate::split::LayoutClassification;
use crate::{CleanupOptions, OrthogonalRotation, OutputMode};
#[cfg(test)]
use evb_native_support::bounded_io::deserialize_json_file_bounded;
use evb_native_support::{NativeError, NativeErrorCode};
use scan_primitives::{BinaryImage, GrayImage, RgbImage};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::path::Path;
use std::{
    borrow::Cow,
    error::Error,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// One page's result metadata, as a manifest writes it to the page's metadata
/// file. The browser engine hands an analysis back to plan the next step, so
/// every field the file carries round-trips exactly; the skipped fields are
/// reconciliation inputs the file never carries, which travel beside it as a
/// [`ReconciliationCandidate`](crate::engine::batch_reconciliation::ReconciliationCandidate).
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PageResultMetadata {
    pub(crate) version: u32,
    pub(crate) source_page_index: usize,
    pub(crate) layout_classification: LayoutClassification,
    pub(crate) layout_confidence: f64,
    pub(crate) cutter_x_px: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) split_seam: Option<crate::protocol::manifest_v3::SplitSeamPolyline>,
    pub(crate) rotation_degrees: OrthogonalRotation,
    pub(crate) canvas_scope: CanvasScope,
    pub(crate) excluded: bool,
    pub(crate) blank_outputs_skipped: usize,
    pub(crate) output_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) outputs: Vec<crate::engine::render::AnalysisOutputMetadata>,
    pub(crate) tier1_verdict: LayoutClassification,
    pub(crate) reconciled: bool,
    pub(crate) cluster_agreement: f64,
    pub(crate) split_diagnostics: crate::split::SplitDiagnostics,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) document_prior: Option<crate::split::DocumentPrior>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text_axis: Option<crate::engine::text_axis::TextAxisHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recommended_output_mode: Option<crate::OutputMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recommended_output_mode_confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recommended_output_mode_reason:
        Option<crate::mode_select::OutputModeRecommendationReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) soft_alpha_foreground_recommendation: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) output_mode_diagnostics: Option<crate::mode_select::OutputModeDiagnostics>,
    /// The analysis is of the page's alternate view, which proved a spread
    /// its primary view hid.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
    pub(crate) alternate_view: bool,
    /// What the layout rests on. Absent from results written before it was
    /// recorded, which reads as unknown, never as proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub(crate) layout_decision_basis: Option<crate::split::LayoutDecisionBasis>,
    /// The page's own first-pass confidence, kept beside the reconciled one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub(crate) first_pass_confidence: Option<f64>,
    /// Present only while the page stays unresolved against a strong cohort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub(crate) cohort_conflict: Option<crate::split::CohortConflict>,
    /// On a whole-sheet fallback only: the one leaf a verified clean cut
    /// leaves holding content, the other being empty paper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub(crate) suggested_keep_half: Option<crate::split::KeepHalfSuggestion>,
    /// The page plan's measured source-space cleanup geometry: owned vertical
    /// acquisition marks and the certified cut's leaf boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub(crate) source_cleanup_geometry:
        Option<crate::domain::source_geometry::SourceCleanupGeometry>,
    #[serde(skip)]
    pub(crate) rotated_width: usize,
    #[serde(skip)]
    pub(crate) rotated_height: usize,
    #[serde(skip)]
    pub(crate) candidate_cutter_ratio: Option<f64>,
    #[serde(skip)]
    pub(crate) whitespace_score: f64,
    #[serde(skip)]
    pub(crate) reconciliation_eligible: bool,
    #[serde(skip)]
    pub(crate) tier1_confidence: f64,
    #[serde(skip)]
    pub(crate) calibration_stroke_width_px: Option<f64>,
    #[serde(skip)]
    pub(crate) calibration_x_height_px: Option<f64>,
}

pub(crate) const MAX_DETAIL_METADATA_BYTES: usize = 16 * 1024 * 1024;
const SOFT_FOREGROUND_MAX_DPI: f64 = 300.0;
type DecodedPageInputs = (Option<Arc<raster::DecodedRaster>>, Option<Arc<GrayImage>>);

/// The rasters a page render reads, by the role each plays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageRaster {
    Input,
    CanonicalAnalysis,
    TrustedForegroundMask,
    TrustedMrcBackground,
}

/// Where one page's rasters come from. The CLI decodes the manifest page's
/// files; the browser engine decodes the bytes its request carries. Every
/// decision after decoding is shared, so both routes produce the same output.
pub(crate) trait PageRasterSource {
    fn has(&self, raster: PageRaster) -> bool;
    /// The fixed analysis plane is the page input itself.
    fn analysis_is_input(&self) -> bool;
    /// True when the input attachment carries a raw PPM P6 signature.
    fn input_is_ppm(&self) -> bool;
    fn input_may_have_chroma(&self, options: &CleanupOptions) -> Result<bool, NativeError>;
    fn read_image(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<raster::DecodedRaster, NativeError>;
    fn read_gray(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError>;
    fn read_foreground_selection(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError>;
    /// The base render a detail render refines, which a source offers only
    /// when its page carries a detail plan.
    fn read_detail_sources(
        &self,
        options: &CleanupOptions,
    ) -> Result<DetailSourceRasters, NativeError>;
}

/// The already-rendered page a detail render refines.
pub(crate) struct DetailSourceRasters {
    pub(crate) base_metadata: CleanupMetadata,
    pub(crate) base_source: raster::DecodedRaster,
    pub(crate) base_cleaned: Option<raster::DecodedRaster>,
}

#[cfg(test)]
fn page_raster_path(page: &Page, raster: PageRaster) -> Option<&Path> {
    match raster {
        PageRaster::Input => Some(&page.input_path),
        PageRaster::CanonicalAnalysis => page.analysis_input_path.as_deref(),
        PageRaster::TrustedForegroundMask => page.trusted_foreground_mask_path.as_deref(),
        PageRaster::TrustedMrcBackground => page.trusted_mrc_background_path.as_deref(),
    }
}

#[cfg(test)]
impl Page {
    fn read_raster<T>(
        &self,
        raster: PageRaster,
        read: impl FnOnce(&Path) -> Result<T, raster::RasterReadError>,
    ) -> Result<T, NativeError> {
        let path = page_raster_path(self, raster)
            .ok_or_else(|| invalid(format!("Page has no {raster:?} raster")))?;
        read(path).map_err(|error| map_raster_error(error, path, self.source_page_index))
    }
}

#[cfg(test)]
impl PageRasterSource for Page {
    fn has(&self, raster: PageRaster) -> bool {
        page_raster_path(self, raster).is_some()
    }

    fn analysis_is_input(&self) -> bool {
        self.analysis_input_path.as_ref() == Some(&self.input_path)
    }

    fn input_is_ppm(&self) -> bool {
        raster::file_is_ppm(&self.input_path).unwrap_or(false)
    }

    fn input_may_have_chroma(&self, options: &CleanupOptions) -> Result<bool, NativeError> {
        self.read_raster(PageRaster::Input, |path| {
            raster::input_may_have_chroma(path, options.max_pixels, options.max_dimension)
        })
    }

    fn read_image(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<raster::DecodedRaster, NativeError> {
        self.read_raster(raster, |path| {
            raster::read_image(path, options.max_pixels, options.max_dimension)
        })
    }

    fn read_gray(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError> {
        self.read_raster(raster, |path| {
            raster::read_gray(path, options.max_pixels, options.max_dimension)
        })
    }

    fn read_foreground_selection(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError> {
        self.read_raster(raster, |path| {
            raster::read_foreground_selection(path, options.max_pixels, options.max_dimension)
        })
    }

    fn read_detail_sources(
        &self,
        options: &CleanupOptions,
    ) -> Result<DetailSourceRasters, NativeError> {
        let detail_plan = self
            .detail_render_plan
            .as_ref()
            .ok_or_else(|| invalid("Page has no detail render plan"))?;
        let base_metadata: CleanupMetadata = deserialize_json_file_bounded(
            &detail_plan.base_metadata_path,
            MAX_DETAIL_METADATA_BYTES,
            "detail base metadata",
        )
        .map_err(|error| {
            if error.code == NativeErrorCode::TooLarge {
                error
            } else {
                invalid(format!(
                    "Invalid detail base metadata {}: {error}",
                    detail_plan.base_metadata_path.display(),
                ))
            }
        })?;
        let base_source = raster::read_image(
            &detail_plan.base_raster_path,
            options.max_pixels,
            options.max_dimension,
        )
        .map_err(|error| {
            map_raster_error(error, &detail_plan.base_raster_path, self.source_page_index)
        })?;
        let base_cleaned = detail_plan
            .base_cleaned_raster_path
            .as_ref()
            .map(|path| {
                raster::read_image(path, options.max_pixels, options.max_dimension)
                    .map_err(|error| map_raster_error(error, path, self.source_page_index))
            })
            .transpose()?;
        Ok(DetailSourceRasters {
            base_metadata,
            base_source,
            base_cleaned,
        })
    }
}

/// Everything one page render needs besides its rasters.
pub(crate) struct PageRenderRequest<'a> {
    pub(crate) options: &'a CleanupOptions,
    pub(crate) source_page_index: usize,
    pub(crate) analysis_dpi: Option<f64>,
    pub(crate) document_prior: Option<crate::split::DocumentPrior>,
    pub(crate) detail_render_plan: Option<&'a DetailRenderGeometry>,
    pub(crate) canvas_scope: CanvasScope,
    pub(crate) final_render: bool,
    /// Every output can take a background and a foreground layer, so a final
    /// render may publish the separable layers instead of the composite.
    pub(crate) layer_destinations: bool,
    pub(crate) page_ink_consistency: Option<PageInkConsistencyContext>,
}

impl<'a> PageRenderRequest<'a> {
    #[cfg(test)]
    fn for_page(
        page: &'a Page,
        canvas_scope: CanvasScope,
        final_render: bool,
        page_ink_consistency: Option<PageInkConsistencyContext>,
    ) -> Self {
        Self {
            options: &page.options,
            source_page_index: page.source_page_index,
            analysis_dpi: page.analysis_dpi,
            document_prior: page.document_prior,
            detail_render_plan: page.detail_render_plan.as_ref().map(|plan| &plan.geometry),
            canvas_scope,
            final_render,
            layer_destinations: false,
            page_ink_consistency,
        }
    }
}

/// One cleaned page before publication.
pub(crate) struct RenderedPage {
    pub(crate) outputs: Vec<CleanupResult>,
    pub(crate) classification: LayoutClassification,
    pub(crate) metadata: PageResultMetadata,
    /// The options the page was cleaned with, at its scan resolution.
    pub(crate) options: CleanupOptions,
}

pub(crate) fn map_analysis_error(error: crate::engine::render::AnalysisError) -> NativeError {
    let (code, message) = match error {
        crate::engine::render::AnalysisError::Invalid(message) => {
            (NativeErrorCode::InvalidRequest, message)
        }
        crate::engine::render::AnalysisError::TooLarge(message) => {
            (NativeErrorCode::TooLarge, message)
        }
        crate::engine::render::AnalysisError::Canceled(message) => (NativeErrorCode::Io, message),
    };
    NativeError::new(code, message)
}

pub(crate) fn decode_page_inputs(
    source: &impl PageRasterSource,
    options: &CleanupOptions,
    cache: &PageCache,
    retain_decoded: bool,
    decode_color: bool,
) -> Result<DecodedPageInputs, Box<dyn Error>> {
    let color_input = if decode_color {
        let key = StageCacheKey::decoded(&cache.source, true, options);
        let cached = retain_decoded
            .then(|| {
                cache
                    .shared
                    .lock()
                    .ok()
                    .and_then(|mut shared| shared.get::<raster::DecodedRaster>(&key))
            })
            .flatten();
        Some(if let Some(cached) = cached {
            cached
        } else {
            let decoded = Arc::new(source.read_image(PageRaster::Input, options)?);
            if retain_decoded {
                let bytes = decoded.gray.data().len().saturating_add(
                    decoded
                        .rgb
                        .width()
                        .saturating_mul(decoded.rgb.height())
                        .saturating_mul(3),
                );
                if let Ok(mut shared) = cache.shared.lock() {
                    shared.insert(key, Arc::clone(&decoded), bytes);
                }
            }
            decoded
        })
    } else {
        None
    };
    let gray_input = if color_input.is_none() {
        let key = StageCacheKey::decoded(&cache.source, false, options);
        let cached = retain_decoded
            .then(|| {
                cache
                    .shared
                    .lock()
                    .ok()
                    .and_then(|mut shared| shared.get::<GrayImage>(&key))
            })
            .flatten();
        Some(if let Some(cached) = cached {
            cached
        } else {
            let decoded = Arc::new(source.read_gray(PageRaster::Input, options)?);
            if retain_decoded {
                let bytes = decoded.data().len();
                if let Ok(mut shared) = cache.shared.lock() {
                    shared.insert(key, Arc::clone(&decoded), bytes);
                }
            }
            decoded
        })
    } else {
        None
    };
    Ok((color_input, gray_input))
}

/// Cleans one page in memory: decode, analysis, render and the page's result
/// metadata. The CLI publishes what this returns to the manifest's files; the
/// browser engine returns it to its caller.
pub(crate) fn render_page(
    source: &impl PageRasterSource,
    request: PageRenderRequest<'_>,
    cache: &PageCache,
    is_canceled: &AtomicBool,
) -> Result<RenderedPage, Box<dyn Error>> {
    render_page_with_fast_path(source, request, cache, is_canceled, true)
}

fn is_ocr_polarity_only_fast_path_eligible(
    source: &impl PageRasterSource,
    options: &CleanupOptions,
    analysis_dpi: Option<f64>,
    document_prior: Option<crate::split::DocumentPrior>,
    detail_render_plan: Option<&DetailRenderGeometry>,
    canvas_scope: CanvasScope,
    final_render: bool,
    layer_destinations: bool,
    page_ink_consistency: Option<PageInkConsistencyContext>,
) -> bool {
    !final_render
        && !layer_destinations
        && canvas_scope == CanvasScope::Page
        && detail_render_plan.is_none()
        && document_prior.is_none()
        && analysis_dpi.is_none()
        && page_ink_consistency.is_none()
        && !source.has(PageRaster::CanonicalAnalysis)
        && !source.has(PageRaster::TrustedForegroundMask)
        && !source.has(PageRaster::TrustedMrcBackground)
        && source.input_is_ppm()
        && options.is_pinned_ocr_polarity_only()
}

fn render_page_with_fast_path(
    source: &impl PageRasterSource,
    request: PageRenderRequest<'_>,
    cache: &PageCache,
    is_canceled: &AtomicBool,
    allow_ocr_polarity_fast_path: bool,
) -> Result<RenderedPage, Box<dyn Error>> {
    let PageRenderRequest {
        options,
        source_page_index,
        analysis_dpi,
        document_prior,
        detail_render_plan,
        canvas_scope,
        final_render,
        layer_destinations,
        page_ink_consistency,
    } = request;
    if is_canceled.load(Ordering::Acquire) {
        return Err(crate::engine::cancellation_error().into());
    }
    let options = options.clone();
    options.validate().map_err(invalid)?;
    let mut timings = PageStageTimings::default();
    crate::sub_page_progress::report_sub_page_stage(crate::sub_page_progress::SubPageStage::Decode);
    let decode_started = Instant::now();
    // Strict pinned `ocr_polarity_only` P6 preview fast path: decode gray-only
    // and return passthrough P5 directly whenever neither the dark-cover
    // candidate gate nor any fail-closed blankness route can fire. Dark covers
    // and potential blank/edge leaves drop the gray buffer and fall through to
    // the full RGB decode + incumbent pipeline so chroma veto and faint-stroke
    // behavior stay byte-identical.
    if allow_ocr_polarity_fast_path
        && is_ocr_polarity_only_fast_path_eligible(
            source,
            &options,
            analysis_dpi,
            document_prior,
            detail_render_plan,
            canvas_scope,
            final_render,
            layer_destinations,
            page_ink_consistency,
        )
    {
        let gray = source.read_gray(PageRaster::Input, &options)?;
        if is_canceled.load(Ordering::Acquire) {
            return Err(crate::engine::cancellation_error().into());
        }
        let scan_options = options.at_scan_resolution(gray.width(), gray.height());
        if !crate::bw::is_dark_background_ocr_candidate(&gray)
            && !may_fail_closed_blank(&gray, scan_options.dpi)
        {
            if is_canceled.load(Ordering::Acquire) {
                return Err(crate::engine::cancellation_error().into());
            }
            let (width, height) = (gray.width(), gray.height());
            let result =
                ocr_polarity_only_passthrough_result(gray, &scan_options, source_page_index)
                    .map_err(map_analysis_error)?;
            return finalize_rendered_page(
                result,
                scan_options,
                source_page_index,
                canvas_scope,
                document_prior,
                final_render,
                width,
                height,
            );
        }
        // Release the gray-only buffer before re-decoding full RGB on fallback.
        drop(gray);
    }
    // Render pages retain reusable analysis-stage artifacts, but decoded
    // source rasters are intentionally scoped to this invocation. Analyze's
    // classification path opts into decoded memoization below because its
    // document-prior reconciliation may replay a page.
    // Unsealed source cleanup needs chroma to distinguish rules from rails, and
    // a shared canonical analysis plane needs chroma for the blank-page veto.
    // Keep RGB scoped to canonical analysis when the renderer itself only needs
    // grayscale or bilevel pixels.
    let mode_needs_color = matches!(
        options.output_mode,
        OutputMode::Color | OutputMode::Mixed | OutputMode::Auto
    );
    let shared_canonical_analysis =
        source.has(PageRaster::CanonicalAnalysis) && source.analysis_is_input();
    let input_may_have_chroma = if !mode_needs_color
        && (options.source_cleanup_geometry.is_none() || shared_canonical_analysis)
    {
        source.input_may_have_chroma(&options)?
    } else {
        false
    };
    let renderer_needs_color =
        mode_needs_color || (options.source_cleanup_geometry.is_none() && input_may_have_chroma);
    let decode_color = renderer_needs_color || (shared_canonical_analysis && input_may_have_chroma);
    let (color_input, gray_input) =
        decode_page_inputs(source, &options, cache, false, decode_color)?;
    if is_canceled.load(Ordering::Acquire) {
        return Err(crate::engine::cancellation_error().into());
    }
    timings.decode_ms += decode_started.elapsed().as_secs_f64() * 1_000.0;
    let input_gray = color_input
        .as_ref()
        .map(|input| &input.gray)
        .or(gray_input.as_deref())
        .expect("cleanup input is initialized");
    let options = options.at_scan_resolution(input_gray.width(), input_gray.height());
    let canonical_analysis_input = (source.has(PageRaster::CanonicalAnalysis)
        && !source.analysis_is_input())
    .then(|| {
        source
            .read_image(PageRaster::CanonicalAnalysis, &options)
            .map(Arc::new)
    })
    .transpose()?;
    let canonical_analysis = source.has(PageRaster::CanonicalAnalysis).then(|| {
        let (gray, color) = if source.analysis_is_input() {
            // A preview names one raster as both its input and its analysis
            // plane; reuse the already-decoded input (gray-only or RGB) instead
            // of re-decoding it a second time.
            (input_gray, color_input.as_ref().map(|input| &input.rgb))
        } else {
            let canonical = canonical_analysis_input
                .as_ref()
                .expect("decoded canonical analysis input is initialized");
            (&canonical.gray, Some(&canonical.rgb))
        };
        CanonicalAnalysisPlane {
            gray,
            color,
            dpi: analysis_dpi.expect("validated fixed analysis raster has a DPI")
                * options.placement_scale,
        }
    });
    if let Some(canonical) = canonical_analysis.as_ref() {
        if !aspect_ratio_matches(
            input_gray.width(),
            input_gray.height(),
            canonical.gray.width(),
            canonical.gray.height(),
        ) {
            return Err(invalid(format!(
                "Fixed analysis raster aspect ratio does not match page input: {}x{} versus {}x{}",
                canonical.gray.width(),
                canonical.gray.height(),
                input_gray.width(),
                input_gray.height(),
            ))
            .into());
        }
    }
    let trusted_foreground = source
    .has(PageRaster::TrustedForegroundMask)
    .then(|| {
        let selection =
            source.read_foreground_selection(PageRaster::TrustedForegroundMask, &options)?;
        if !aspect_ratio_matches(
            input_gray.width(),
            input_gray.height(),
            selection.width(),
            selection.height(),
        ) {
            return Err(invalid(format!(
                "Trusted foreground mask aspect ratio does not match page input: {}x{} versus {}x{}",
                selection.width(),
                selection.height(),
                input_gray.width(),
                input_gray.height(),
            )));
        }
        let selection_width = selection.width();
        Ok((
            normalize_trusted_foreground_selection(&selection, input_gray),
            selection_width,
        ))
    })
    .transpose()?;
    let trusted_foreground_source_width = trusted_foreground
        .as_ref()
        .map(|(_, selection_width)| *selection_width);
    let trusted_foreground_mask = trusted_foreground.map(|(mask, _)| mask);
    let trusted_mrc_background = source
        .has(PageRaster::TrustedMrcBackground)
        .then(|| {
            let background = source.read_gray(PageRaster::TrustedMrcBackground, &options)?;
            let (background_width, background_height) = (background.width(), background.height());
            if !aspect_ratio_matches(
                input_gray.width(),
                input_gray.height(),
                background_width,
                background_height,
            ) {
                return Err(invalid(format!(
                "Trusted MRC background aspect ratio does not match page input: {}x{} versus {}x{}",
                background_width,
                background_height,
                input_gray.width(),
                input_gray.height(),
            )));
            }
            Ok(background)
        })
        .transpose()?;
    let trusted_selection_incomplete = trusted_mrc_background
        .as_ref()
        .zip(trusted_foreground_source_width)
        .is_some_and(|(background, selection_width)| {
            trusted_selection_is_incomplete(selection_width, background.width())
        });
    // A full-resolution background marks producer pages whose selection mask
    // is not a complete ink carrier. Keep the compatibility hint available to
    // late output-mode resolution. The renderer rebuilds the background while
    // retaining selected ink and raw-supported additions in the foreground.
    let mut options = options;
    options.trusted_selection_incomplete = trusted_selection_incomplete;
    options.trusted_mrc_source_available = trusted_mrc_background.is_some();
    options.page_ink_consistency = (options.output_mode == OutputMode::Bw
        && options.thickness == 0
        && !options.trusted_selection_incomplete
        && trusted_foreground_mask.is_some())
    .then_some(page_ink_consistency)
    .flatten();
    if trusted_mrc_background.is_some() != trusted_foreground_mask.is_some() {
        return Err(Box::new(invalid(
            "Trusted MRC evidence must provide both background and foreground selection layers",
        )));
    }
    let create_mixed_layers = final_render && layer_destinations;
    let render_color = renderer_needs_color
        .then(|| color_input.as_ref().map(|input| &input.rgb))
        .flatten();
    let result = if let Some(detail_plan) = detail_render_plan {
        let DetailSourceRasters {
            base_metadata,
            base_source,
            base_cleaned,
        } = source.read_detail_sources(&options)?;
        clean_detail_page_with_color_cancellable(
            DetailRenderSources {
                source_crop: input_gray,
                color_source_crop: color_input.as_ref().map(|input| &input.rgb),
                base_source: &base_source.gray,
                base_color_source: Some(&base_source.rgb),
                base_cleaned: base_cleaned
                    .as_ref()
                    .map(|cleaned| (&cleaned.gray, Some(&cleaned.rgb))),
            },
            &options,
            source_page_index,
            detail_plan,
            &base_metadata,
            &mut timings,
            is_canceled,
        )
        .map_err(map_analysis_error)?
    } else {
        clean_page_with_color_and_document_prior_cached(
            input_gray,
            render_color,
            canonical_analysis,
            trusted_foreground_mask.as_ref(),
            trusted_mrc_background.as_ref(),
            &options,
            source_page_index,
            document_prior,
            cache,
            create_mixed_layers,
            // A concrete mode may have come from the user's setting or from
            // the already-completed document detector. In either case the
            // render has no reason to run mode recommendation again. Automatic
            // pages without reusable evidence still compute it here.
            options.output_mode == OutputMode::Auto,
            // `render_page` publishes `text_axis: None`, so skip computing it.
            false,
            !final_render,
            // Resolved B&W derives no text-tone curve; tone alpha is only read
            // when a final render may publish it or matched document-canvas
            // geometry may inspect a collapsed gray leaf.
            final_render || (options.match_page_size && !options.ocr_mode),
            &mut timings,
            is_canceled,
        )
        .map_err(map_analysis_error)?
    };
    if is_canceled.load(Ordering::Acquire) {
        return Err(crate::engine::cancellation_error().into());
    }
    finalize_rendered_page(
        result,
        options,
        source_page_index,
        canvas_scope,
        document_prior,
        final_render,
        input_gray.width(),
        input_gray.height(),
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_rendered_page(
    mut result: PageCleanupResult,
    options: CleanupOptions,
    source_page_index: usize,
    canvas_scope: CanvasScope,
    document_prior: Option<crate::split::DocumentPrior>,
    final_render: bool,
    input_width: usize,
    input_height: usize,
) -> Result<RenderedPage, Box<dyn Error>> {
    if final_render && result.classification == LayoutClassification::TwoPageSpread {
        // The matched-canvas planner must measure the same visible raster that
        // the compact manifest will publish. Mixed layers are useful for the
        // single-page layered path, but their mask/background planes can have
        // different crop headroom; restoring the spread composite first keeps
        // the shared vertical anchor in the composite's source coordinates.
        for output in &mut result.outputs {
            if output.mixed_layers.is_some() {
                restore_mixed_composite_from_layers(output);
            }
        }
    }
    for output in &mut result.outputs {
        output.metadata.canvas_scope = canvas_scope;
        report_in_placement_units(&mut output.metadata, &options);
    }
    if options.ocr_mode
        && (result.outputs.len() != 1
            || result.outputs[0].image.width() != input_width
            || result.outputs[0].image.height() != input_height)
    {
        return Err(invalid("OCR mode changed output dimensions").into());
    }
    let page_metadata = PageResultMetadata {
        version: crate::protocol::manifest_v3::VERSION,
        source_page_index,
        layout_classification: result.classification,
        layout_confidence: result.layout_confidence,
        cutter_x_px: result.cutter_x,
        split_seam: result.split_seam,
        rotation_degrees: result.rotation,
        canvas_scope,
        excluded: result.excluded,
        blank_outputs_skipped: result.blank_outputs_skipped,
        output_count: result.outputs.len(),
        outputs: Vec::new(),
        tier1_verdict: result.reconciliation.tier1_verdict,
        reconciled: result.reconciliation.reconciled,
        cluster_agreement: result.reconciliation.cluster_agreement,
        split_diagnostics: result.split_diagnostics,
        document_prior,
        text_axis: None,
        recommended_output_mode: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.mode),
        recommended_output_mode_confidence: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.confidence),
        recommended_output_mode_reason: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.reason),
        soft_alpha_foreground_recommendation: result
            .output_mode_recommendation
            .filter(|recommendation| recommendation.mode == OutputMode::Mixed)
            .map(|recommendation| recommendation.prefer_soft_alpha_foreground),
        output_mode_diagnostics: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.diagnostics),
        alternate_view: false,
        layout_decision_basis: None,
        first_pass_confidence: None,
        cohort_conflict: None,
        suggested_keep_half: None,
        source_cleanup_geometry: result.source_cleanup_geometry,
        rotated_width: if matches!(
            options.rotation,
            OrthogonalRotation::Clockwise90 | OrthogonalRotation::Clockwise270
        ) {
            input_height
        } else {
            input_width
        },
        rotated_height: if matches!(
            options.rotation,
            OrthogonalRotation::Clockwise90 | OrthogonalRotation::Clockwise270
        ) {
            input_width
        } else {
            input_height
        },
        candidate_cutter_ratio: result
            .cutter_x
            .map(|cutter| cutter / input_width.max(1) as f64),
        whitespace_score: 0.0,
        reconciliation_eligible: false,
        tier1_confidence: result.layout_confidence,
        calibration_stroke_width_px: None,
        calibration_x_height_px: None,
    };
    Ok(RenderedPage {
        outputs: result.outputs,
        classification: result.classification,
        metadata: page_metadata,
        options,
    })
}

/// The file type of an output's background destination: PPM or PGM by its
/// extension, PNG otherwise. A continuous-tone PPM is the managed handoff to
/// the PDF assembler, which JPEG-encodes it at once; a lossless PNG would be
/// encoded here only to be decoded again there.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub(crate) enum BackgroundFile {
    Png,
    Ppm,
    Pgm,
}

impl BackgroundFile {}

/// The planes one output's destination takes besides its composite and
/// metadata, which every destination takes. The CLI reads them off a manifest
/// output's paths; the browser engine off its request.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OutputPlanes {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) bilevel: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) background: Option<BackgroundFile>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) foreground_mask: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) foreground_alpha: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) picture_mask: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) tone_preservation_alpha: bool,
}

impl OutputPlanes {
    /// Every output can take a background and a foreground layer, so a final
    /// render may publish the separable layers instead of the composite.
    pub(crate) fn take_layers(outputs: &[Self]) -> bool {
        !outputs.is_empty()
            && outputs
                .iter()
                .all(|output| output.background.is_some() && output.foreground_mask)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlaneRole {
    Composite,
    Bilevel,
    Background,
    ForegroundMask,
    ForegroundAlpha,
    PictureMask,
    TonePreservationAlpha,
}

pub(crate) enum PlanePixels<'a> {
    Gray(Cow<'a, GrayImage>),
    Rgb(Cow<'a, RgbImage>),
    Bilevel(&'a BinaryImage),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlaneFile {
    Png,
    /// PBM P4: packed rows, most significant bit first, one is black.
    Pbm,
    /// PPM P6; a gray plane repeats each sample in all three channels.
    Ppm,
    /// PGM P5.
    Pgm,
}

pub(crate) struct OutputPlane<'a> {
    pub(crate) role: PlaneRole,
    pub(crate) pixels: PlanePixels<'a>,
    pub(crate) file: PlaneFile,
}

impl OutputPlane<'_> {
    pub(crate) fn encode(&self) -> Result<Vec<u8>, String> {
        match (&self.pixels, self.file) {
            (PlanePixels::Gray(image), PlaneFile::Png) => png::encode_gray(image),
            (PlanePixels::Gray(image), PlaneFile::Ppm) => raster::encode_gray_ppm(image),
            (PlanePixels::Gray(image), PlaneFile::Pgm) => raster::encode_gray_pgm(image),
            (PlanePixels::Rgb(image), PlaneFile::Png) => png::encode_rgb(image),
            (PlanePixels::Rgb(image), PlaneFile::Ppm) => raster::encode_rgb_ppm(image),
            (PlanePixels::Bilevel(image), PlaneFile::Pbm) => pbm::encode_p4_bilevel(image),
            _ => Err(self.unsupported()),
        }
    }

    fn unsupported(&self) -> String {
        format!("The {:?} plane has no {:?} encoding", self.role, self.file)
    }
}

/// Where a finished output's planes go: the manifest's files for the CLI, the
/// result frame for the browser engine.
pub(crate) trait PlaneSink {
    fn publish(&mut self, plane: &OutputPlane<'_>) -> Result<(), String>;
    /// Withdraws a plane after its output fell back to another representation.
    fn discard(&mut self, role: PlaneRole);
}

/// A finished page: every output in the representation it is published in,
/// matched to the document canvas where the page asks for it.
pub(crate) struct FinishedPage {
    pub(crate) outputs: Vec<FinishedOutput>,
    pub(crate) metadata: PageResultMetadata,
    /// The options the page was cleaned with, at its scan resolution.
    pub(crate) options: CleanupOptions,
}

pub(crate) struct FinishedOutput {
    pub(crate) result: CleanupResult,
    planes: OutputPlanes,
    final_render: bool,
    layers: Option<LayerPlan>,
    matched_in_memory: bool,
}

/// How a final output's separable layers are published.
struct LayerPlan {
    background_file: BackgroundFile,
    background_width: usize,
    background_height: usize,
    background_dpi: f64,
    /// The soft foreground's published size when it is smaller than the page.
    foreground_alpha_size: Option<(usize, usize)>,
    foreground_kind: LayeredForegroundKind,
    foreground_dpi: Option<f64>,
}

impl LayerPlan {
    fn background_plane<'a>(&self, layers: &'a MixedLayers) -> OutputPlane<'a> {
        let (width, height) = (self.background_width, self.background_height);
        let (pixels, file) = if let Some(color) = &layers.color_background {
            let pixels = if color.width() != width || color.height() != height {
                Cow::Owned(color.resample_to_dimensions(width, height))
            } else {
                Cow::Borrowed(color)
            };
            let file = match self.background_file {
                BackgroundFile::Ppm => PlaneFile::Ppm,
                BackgroundFile::Pgm => PlaneFile::Pgm,
                BackgroundFile::Png => PlaneFile::Png,
            };
            (PlanePixels::Rgb(pixels), file)
        } else {
            let pixels =
                if layers.background.width() != width || layers.background.height() != height {
                    Cow::Owned(layers.background.downscale_to_dimensions(width, height))
                } else {
                    Cow::Borrowed(&layers.background)
                };
            let file = match self.background_file {
                BackgroundFile::Ppm => PlaneFile::Ppm,
                BackgroundFile::Pgm => PlaneFile::Pgm,
                BackgroundFile::Png => PlaneFile::Png,
            };
            (PlanePixels::Gray(pixels), file)
        };
        OutputPlane {
            role: PlaneRole::Background,
            pixels,
            file,
        }
    }

    fn foreground_plane<'a>(&self, layers: &'a MixedLayers) -> OutputPlane<'a> {
        match &layers.foreground_alpha {
            Some(alpha) => OutputPlane {
                role: PlaneRole::ForegroundAlpha,
                pixels: PlanePixels::Gray(match self.foreground_alpha_size {
                    Some((width, height)) => {
                        Cow::Owned(alpha.downscale_to_dimensions(width, height))
                    }
                    None => Cow::Borrowed(alpha),
                }),
                file: PlaneFile::Pgm,
            },
            None => OutputPlane {
                role: PlaneRole::ForegroundMask,
                pixels: PlanePixels::Bilevel(&layers.foreground_mask),
                file: PlaneFile::Pbm,
            },
        }
    }
}

/// Places a rendered page's outputs on the document canvas when it is a final
/// matched render, and decides how each is published: its bilevel plane, its
/// separable layers or its composite. The pixels are produced as each plane is
/// published, so a page holds no more than the CLI writing it file by file.
pub(crate) fn finish_page(
    rendered: RenderedPage,
    final_render: bool,
    document_canvas: Option<DocumentCanvas>,
    planes: Vec<OutputPlanes>,
) -> Result<FinishedPage, NativeError> {
    let RenderedPage {
        mut outputs,
        classification,
        metadata,
        options,
    } = rendered;
    debug_assert_eq!(outputs.len(), planes.len());
    let matched_canvas = if final_render && options.match_page_size && !options.ocr_mode {
        let canvas = document_canvas
            .ok_or_else(|| invalid("Matched page size requires a documentCanvas plan"))?;
        // PDF page matching is a physical-points contract. Each page keeps
        // the DPI at which it was actually cleaned.
        Some(matched_canvas_for_options(canvas, &options)?)
    } else {
        None
    };
    let matched_placements = if let Some(canvas) = matched_canvas {
        let mut saved_optical_bounds = Vec::with_capacity(outputs.len());
        let geometry_outputs = outputs
            .iter()
            .map(|output| {
                let mut geometry = geometry_output_from_cleanup_result(output, &options);
                saved_optical_bounds.push(
                    output
                        .metadata
                        .content_box
                        .is_some()
                        .then_some(geometry.optical_content_bounds_x)
                        .flatten(),
                );
                geometry.optical_content_bounds_x = PLACEMENT_CENTERING_BOUNDS_X;
                geometry
            })
            .collect::<Vec<_>>();
        plan_canvas_placements(&geometry_outputs, &canvas)
            .into_iter()
            .zip(saved_optical_bounds)
            .map(|(mut placement, optical_bounds)| {
                placement.optical_content_bounds_x = optical_bounds;
                Some((placement, canvas))
            })
            .collect::<Vec<_>>()
    } else {
        vec![None; outputs.len()]
    };
    let mut finished = Vec::with_capacity(outputs.len());
    for ((mut output, planes), matched_placement) in
        outputs.drain(..).zip(planes).zip(matched_placements)
    {
        let layer_destinations_available = final_render
            && output.mixed_layers.as_ref().is_some_and(|layers| {
                planes.background.is_some()
                    && if layers.foreground_alpha.is_some() {
                        planes.foreground_alpha
                    } else {
                        planes.foreground_mask
                    }
            });
        if let Some((placement, canvas)) = matched_placement {
            apply_canvas_metadata(&mut output.metadata, placement, &canvas);
            match_picture_mask_in_memory(&mut output, placement, &canvas);
            match_tone_preservation_alpha_in_memory(&mut output, placement, &canvas);
            let spread_mixed = classification == LayoutClassification::TwoPageSpread
                && output.mixed_layers.is_some();
            if spread_mixed {
                // The shared spread anchor is native canvas geometry. A
                // compact layered manifest has no placement matrix; its
                // WASM/img2pdf assembler scales the background and mask
                // independently and can therefore reintroduce each leaf's
                // intrinsic crop headroom. The composite was restored before
                // planning, so materialize that exact source on the native
                // canvas. Single-page mixed output keeps its layered
                // representation.
                match_primary_raster_in_memory(&mut output, placement, &canvas);
                output.mixed_layers = None;
            } else if layer_destinations_available {
                // Layered and bilevel publication still materializes the
                // document canvas, so its intrinsic output is the placed
                // content rectangle on that grid.
                output.metadata.output_width = placement.content_width;
                output.metadata.output_height = placement.content_height;
                match_layers_in_memory(&mut output, &options, placement, &canvas);
            } else {
                match_primary_raster_in_memory(&mut output, placement, &canvas);
            }
        }
        let layers = match (
            output.mixed_layers.as_ref(),
            planes.background.filter(|_| final_render),
        ) {
            (Some(layers), Some(background_file)) => {
                let foreground_destination = if layers.foreground_alpha.is_some() {
                    planes.foreground_alpha
                } else {
                    planes.foreground_mask
                };
                if !foreground_destination {
                    return Err(invalid(
                        "Layered cleanup output is missing its foreground destination",
                    ));
                }
                // Source-MRC pages already carry the authored high-DPI photo
                // detail through their JPX+smask pair. Only pages without
                // that safe affine reuse need the larger fresh
                // continuous-tone plate.
                let confirmed_picture = output
                    .picture_mask
                    .as_ref()
                    .is_some_and(|mask| mask.count_black() > 0)
                    && !layers.source_mrc;
                let background_dpi = layered_background_dpi(&options, confirmed_picture);
                let (target_width, target_height) =
                    if let Some((_, canvas)) = matched_placement.as_ref() {
                        background_canvas_dimensions(canvas, background_dpi)
                    } else {
                        (
                            ((layers.foreground_mask.width() as f64 * background_dpi
                                / options.placement_dpi())
                            .round() as usize)
                                .max(1),
                            ((layers.foreground_mask.height() as f64 * background_dpi
                                / options.placement_dpi())
                            .round() as usize)
                                .max(1),
                        )
                    };
                let (background_width, background_height) = background_dimensions_to_publish(
                    layers.background.width(),
                    layers.background.height(),
                    target_width,
                    target_height,
                );
                let foreground_alpha_size = layers.foreground_alpha.as_ref().and_then(|alpha| {
                    let foreground_dpi = layered_foreground_dpi(&options);
                    (foreground_dpi < options.placement_dpi()).then(|| {
                        (
                            ((alpha.width() as f64 * foreground_dpi / options.placement_dpi())
                                .round() as usize)
                                .max(1),
                            ((alpha.height() as f64 * foreground_dpi / options.placement_dpi())
                                .round() as usize)
                                .max(1),
                        )
                    })
                });
                Some(LayerPlan {
                    background_file,
                    background_width,
                    background_height,
                    background_dpi,
                    foreground_alpha_size,
                    foreground_kind: if layers.source_mrc {
                        LayeredForegroundKind::SourceMrc
                    } else if layers.foreground_alpha.is_some() {
                        LayeredForegroundKind::SoftAlpha
                    } else {
                        LayeredForegroundKind::Stencil
                    },
                    foreground_dpi: if layers.source_mrc {
                        // The published selection mask remains on the
                        // rendered page grid. The original JP2's own DPI is
                        // retained later by the PDF affine matrix and is not
                        // this raster's metadata.
                        Some(options.placement_dpi())
                    } else {
                        layers
                            .foreground_alpha
                            .is_some()
                            .then(|| layered_foreground_dpi(&options))
                    },
                })
            }
            _ => None,
        };
        finished.push(FinishedOutput {
            result: output,
            planes,
            final_render,
            layers,
            matched_in_memory: matched_placement.is_some(),
        });
    }
    Ok(FinishedPage {
        outputs: finished,
        metadata,
        options,
    })
}

impl FinishedOutput {
    pub(crate) fn matched_in_memory(&self) -> bool {
        self.matched_in_memory
    }

    /// Publishes this output's planes in the CLI's order and records them in
    /// its metadata. A bilevel or layered plane that cannot be published falls
    /// back to the composite with a warning; any other failure is the page's.
    pub(crate) fn publish(&mut self, sink: &mut impl PlaneSink) -> Result<(), NativeError> {
        let result = &mut self.result;
        // A binarized page is already packed bits, and PBM P4 is the same
        // layout: the raster itself decides whether this page has a bilevel
        // primary, so no mode/layer combination has to be re-derived here.
        let mut bilevel_published = false;
        if let Some(binary) = result.image.bilevel().filter(|_| self.planes.bilevel) {
            match sink.publish(&OutputPlane {
                role: PlaneRole::Bilevel,
                pixels: PlanePixels::Bilevel(binary),
                file: PlaneFile::Pbm,
            }) {
                Ok(()) => {
                    result.metadata.bilevel_written = true;
                    bilevel_published = true;
                }
                Err(error) => {
                    sink.discard(PlaneRole::Bilevel);
                    result.metadata.warnings.push(format!(
                        "Bilevel output was not written; the composite fallback was published instead: {error}"
                    ));
                }
            }
        }
        let mut layers_published = false;
        if let Some(plan) = self.layers.take() {
            let layers = result
                .mixed_layers
                .as_ref()
                .expect("a layer plan is made only for an output with layers");
            // The role alone, since producing the plane downsamples the foreground.
            let foreground_role = if layers.foreground_alpha.is_some() {
                PlaneRole::ForegroundAlpha
            } else {
                PlaneRole::ForegroundMask
            };
            let published = sink
                .publish(&plan.background_plane(layers))
                .and_then(|()| sink.publish(&plan.foreground_plane(layers)));
            match published {
                Ok(()) => {
                    result.metadata.layered_written = true;
                    result.metadata.layered_foreground_kind = Some(plan.foreground_kind);
                    result.metadata.layered_background_dpi = Some(plan.background_dpi);
                    result.metadata.layered_foreground_dpi = plan.foreground_dpi;
                    layers_published = true;
                }
                Err(error) => {
                    sink.discard(PlaneRole::Background);
                    sink.discard(foreground_role);
                    restore_mixed_composite_from_layers(result);
                    result.metadata.warnings.push(format!(
                        "Mixed layers were not written safely; the composite fallback was published instead: {error}"
                    ));
                }
            }
        }
        let io = |message: String| NativeError::new(NativeErrorCode::Io, message);
        if self.final_render && self.planes.picture_mask {
            if let Some(mask) = result.picture_mask.as_ref() {
                sink.publish(&OutputPlane {
                    role: PlaneRole::PictureMask,
                    pixels: PlanePixels::Bilevel(mask),
                    file: PlaneFile::Pbm,
                })
                .map_err(io)?;
            }
        }
        if self.final_render && self.planes.tone_preservation_alpha {
            if let Some(alpha) = result.tone_preservation_alpha.as_ref() {
                sink.publish(&OutputPlane {
                    role: PlaneRole::TonePreservationAlpha,
                    pixels: PlanePixels::Gray(Cow::Borrowed(alpha)),
                    file: PlaneFile::Png,
                })
                .map_err(io)?;
            }
        }
        // The composite carries the page only when no primary raster did.
        // Deflating and fsyncing a full-resolution copy beside a published
        // PBM or layer pair buys insurance nobody collects.
        if !bilevel_published && !layers_published {
            let pixels = match &result.color_image {
                Some(color) => PlanePixels::Rgb(Cow::Borrowed(color)),
                None => PlanePixels::Gray(result.image.to_gray()),
            };
            sink.publish(&OutputPlane {
                role: PlaneRole::Composite,
                pixels,
                file: PlaneFile::Png,
            })
            .map_err(io)?;
        }
        Ok(())
    }

    /// The facts document-canvas planning reads off this published output.
    pub(crate) fn geometry(
        &self,
        options: &CleanupOptions,
        source_page_index: usize,
        document_canvas: Option<DocumentCanvas>,
    ) -> GeometryOutput {
        let output = &self.result;
        let (paper_width, paper_height) = matched_output_paper_dimensions_for(
            output.metadata.input_width,
            output.metadata.input_height,
            output.metadata.rotation,
            output.metadata.half,
        );
        let optical_content_bounds_x = output
            .metadata
            .content_box
            .is_some()
            .then(|| optical_content_bounds_x_for_output(output))
            .flatten();
        let mut paper_edge_runs = None;
        let fold_side_near_paper_run =
            if self.matched_in_memory || !options.match_page_size || options.ocr_mode {
                0
            } else if let Some(canvas) = document_canvas {
                let fit = canvas_fit_for(
                    output.image.width(),
                    output.image.height(),
                    paper_width,
                    paper_height,
                    output.metadata.content_box.is_some(),
                    options,
                    &canvas,
                );
                if horizontal_overflow_requires_fold_scan(
                    output.image.width(),
                    output.metadata.half,
                    fit,
                ) {
                    paper_edge_runs
                        .get_or_insert_with(|| paper_edge_runs_for_output(output))
                        .0
                } else {
                    0
                }
            } else {
                0
            };
        let outer_near_paper_edge_runs = if !self.matched_in_memory
            && options.match_page_size
            && !options.ocr_mode
            && optical_content_bounds_x.is_some()
        {
            paper_edge_runs
                .get_or_insert_with(|| paper_edge_runs_for_output(output))
                .1
        } else {
            NearPaperEdgeRuns::default()
        };
        let content_detected = output.metadata.content_box.is_some();
        let spread_content_top = spread_content_top_for_output(output);
        let top_paper_rows = if !self.matched_in_memory
            && options.match_page_size
            && !options.ocr_mode
            && content_detected
            && spread_content_top.is_some()
        {
            top_paper_rows_for_output(output)
        } else {
            0
        };
        GeometryOutput {
            options: options.clone(),
            source_page_index,
            half: output.metadata.half,
            width: output.image.width(),
            height: output.image.height(),
            paper_width,
            paper_height,
            content_detected,
            spread_content_top,
            top_paper_rows,
            optical_content_bounds_x,
            fold_side_near_paper_run,
            outer_near_paper_edge_runs,
            ink_anchor_x: crate::engine::output_geometry::intrinsic_ink_anchor(
                options,
                output.metadata.half,
                output.metadata.ink_landmark_intrinsic_x,
            ),
        }
    }
}

/// Analyzes one page in memory: its layout, content plan and diagnostics.
pub(crate) fn classify_page(
    source: &impl PageRasterSource,
    options: &CleanupOptions,
    source_page_index: usize,
    canvas_scope: CanvasScope,
    document_prior: Option<crate::split::DocumentPrior>,
    recommend_output_mode: bool,
    plan_content: bool,
    cache: &PageCache,
    is_canceled: &AtomicBool,
) -> Result<(PageResultMetadata, PageStageTimings), Box<dyn Error>> {
    if is_canceled.load(Ordering::Acquire) {
        return Err(crate::engine::cancellation_error().into());
    }
    let options = options.clone();
    options.validate().map_err(invalid)?;
    let mut timings = PageStageTimings::default();
    crate::sub_page_progress::report_sub_page_stage(crate::sub_page_progress::SubPageStage::Decode);
    let decode_started = Instant::now();
    // Analyze produces mode-independent diagnostics even when a concrete mode
    // is selected. A concrete final render does not publish or consume those
    // recommendations, so keep that lane grayscale-only.
    let (color_input, gray_input) =
        decode_page_inputs(source, &options, cache, true, recommend_output_mode)?;
    if is_canceled.load(Ordering::Acquire) {
        return Err(crate::engine::cancellation_error().into());
    }
    timings.decode_ms += decode_started.elapsed().as_secs_f64() * 1_000.0;
    let input = color_input
        .as_ref()
        .map(|decoded| &decoded.gray)
        .or(gray_input.as_deref())
        .expect("classification input is initialized");
    let options = options.at_scan_resolution(input.width(), input.height());
    crate::sub_page_progress::report_sub_page_stage(
        crate::sub_page_progress::SubPageStage::Analyze,
    );
    let result = analyze_page_with_color_and_document_prior_cached_cancellable(
        input,
        color_input.as_ref().map(|decoded| &decoded.rgb),
        &options,
        document_prior,
        recommend_output_mode,
        plan_content,
        cache,
        &mut timings,
        is_canceled,
    )
    .map_err(map_analysis_error)?;
    if is_canceled.load(Ordering::Acquire) {
        return Err(crate::engine::cancellation_error().into());
    }
    let page_metadata = PageResultMetadata {
        version: crate::protocol::manifest_v3::VERSION,
        source_page_index,
        layout_classification: result.classification,
        layout_confidence: result.confidence,
        cutter_x_px: result.cutter_x,
        split_seam: result.split_seam,
        rotation_degrees: result.rotation,
        canvas_scope,
        excluded: result.excluded,
        blank_outputs_skipped: 0,
        output_count: if result.excluded {
            0
        } else if result.classification == crate::split::LayoutClassification::TwoPageSpread {
            2
        } else {
            1
        },
        outputs: result.outputs,
        tier1_verdict: result.reconciliation.tier1_verdict,
        reconciled: result.reconciliation.reconciled,
        cluster_agreement: result.reconciliation.cluster_agreement,
        split_diagnostics: result.split_diagnostics,
        document_prior,
        text_axis: result.text_axis,
        recommended_output_mode: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.mode),
        recommended_output_mode_confidence: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.confidence),
        recommended_output_mode_reason: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.reason),
        soft_alpha_foreground_recommendation: result
            .output_mode_recommendation
            .filter(|recommendation| recommendation.mode == OutputMode::Mixed)
            .map(|recommendation| recommendation.prefer_soft_alpha_foreground),
        output_mode_diagnostics: result
            .output_mode_recommendation
            .map(|recommendation| recommendation.diagnostics),
        alternate_view: false,
        layout_decision_basis: Some(result.decision_basis),
        first_pass_confidence: None,
        cohort_conflict: result.cohort_conflict,
        suggested_keep_half: result.suggested_keep_half,
        source_cleanup_geometry: result.source_cleanup_geometry.clone(),
        rotated_width: result.rotated_width,
        rotated_height: result.rotated_height,
        candidate_cutter_ratio: result.candidate_cutter_ratio,
        whitespace_score: result.whitespace_score,
        reconciliation_eligible: matches!(options.layout, crate::LayoutMode::Auto)
            && !options.has_split_evidence()
            && !options.excluded,
        tier1_confidence: if result.reconciliation.reconciled
            || result.reconciliation.cluster_agreement != 0.0
        {
            0.0
        } else {
            result.confidence
        },
        calibration_stroke_width_px: result.calibration_stroke_width_px,
        calibration_x_height_px: result.calibration_x_height_px,
    };
    Ok((page_metadata, timings))
}

/// Restates the resolutions an output reports in its placement's units, which
/// are what place its pixels on the PDF page.
fn report_in_placement_units(metadata: &mut CleanupMetadata, options: &CleanupOptions) {
    let scale = options.placement_scale;
    // Already in placement units. A render-limit event keeps the raster
    // resolution it was measured at, which an enlarged B&W leaf exceeds.
    if scale == 1.0 {
        return;
    }
    metadata.source_dpi /= scale;
    metadata.render_dpi /= scale;
    metadata.requested_render_dpi /= scale;
    for event in &mut metadata.warning_events {
        if let CleanupWarningEvent::RenderDpiLimited {
            applied_dpi_thousandths,
            requested_dpi_thousandths,
        } = event
        {
            *applied_dpi_thousandths =
                quantize_decimal((*applied_dpi_thousandths as f64 / 1_000.0) / scale, 3);
            *requested_dpi_thousandths = quantize_decimal(metadata.requested_render_dpi, 3);
        }
    }
}

/// The soft foreground's resolution in placement units, capped at a physical
/// resolution.
pub(crate) fn layered_foreground_dpi(options: &CleanupOptions) -> f64 {
    options
        .source_dpi()
        .min(options.dpi)
        .min(SOFT_FOREGROUND_MAX_DPI)
        / options.placement_scale
}

pub(crate) fn normalize_trusted_foreground_selection(
    selection: &GrayImage,
    source: &GrayImage,
) -> BinaryImage {
    let high_count = selection
        .data()
        .iter()
        .filter(|&&sample| sample >= 128)
        .count();
    let low_count = selection.data().len().saturating_sub(high_count);
    let high_is_foreground = match high_count.cmp(&low_count) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => {
            let mut high_sum = 0u64;
            let mut low_sum = 0u64;
            for y in 0..selection.height() {
                let source_y = y * source.height() / selection.height().max(1);
                for x in 0..selection.width() {
                    let source_x = x * source.width() / selection.width().max(1);
                    let source_sample = u64::from(source.get(
                        source_x.min(source.width().saturating_sub(1)),
                        source_y.min(source.height().saturating_sub(1)),
                    ));
                    if selection.get(x, y) >= 128 {
                        high_sum += source_sample;
                    } else {
                        low_sum += source_sample;
                    }
                }
            }
            high_sum <= low_sum
        }
    };
    BinaryImage::from_fn_parallel(selection.width(), selection.height(), |x, y| {
        (selection.get(x, y) >= 128) == high_is_foreground
    })
}

#[cfg(test)]
mod moved_tests {
    use super::*;
    use crate::engine::resource_planning::{page_cache_for, request_cache};
    use crate::engine::staged_input::map_raster_error;
    use crate::io::raster::RasterReadError;
    use crate::protocol::manifest_v3::Page;
    use crate::{CleanupOptions, OutputMode};
    use scan_primitives::GrayImage;
    use std::fs;
    use std::path::Path;

    #[test]
    fn trusted_mrc_foreground_uses_sparse_marks_for_either_soft_mask_polarity() {
        let mut source = GrayImage::new(8, 4, 176);
        for x in 2..6 {
            source.set(x, 2, 18);
        }
        let mut sparse_white = GrayImage::new(8, 4, 0);
        let mut dense_white = GrayImage::new(8, 4, 255);
        for x in 2..6 {
            sparse_white.set(x, 2, 255);
            dense_white.set(x, 2, 0);
        }

        let expected = BinaryImage::from_fn_parallel(8, 4, |x, y| y == 2 && (2..6).contains(&x));
        assert_eq!(
            super::normalize_trusted_foreground_selection(&sparse_white, &source),
            expected
        );
        assert_eq!(
            super::normalize_trusted_foreground_selection(&dense_white, &source),
            expected
        );
    }

    #[test]
    fn final_render_publishes_measured_source_cleanup_geometry() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-final-geometry-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        let mut image = GrayImage::new(400, 300, 255);
        for y in 0..image.height() {
            image.row_mut(y)[10..13].fill(0);
        }
        fs::write(&input, crate::io::png::encode_gray(&image).unwrap()).unwrap();
        let page = Page {
            input_path: input,
            analysis_input_path: None,
            analysis_dpi: None,
            trusted_foreground_mask_path: None,
            trusted_mrc_background_path: None,
            source_page_index: 0,
            page_metadata_path: dir.join("page.json"),
            options: CleanupOptions {
                dpi: 150.0,
                output_mode: OutputMode::Color,
                match_page_size: false,
                ..CleanupOptions::default()
            },
            document_prior: None,
            detail_render_plan: None,
            pdf_page: None,
            alternate_input_path: None,
            alternate_view: None,
            outputs: Vec::new(),
        };
        let cache = page_cache_for(&page, &request_cache()).unwrap();
        let rendered = render_page(
            &page,
            PageRenderRequest::for_page(&page, CanvasScope::Page, true, None),
            &cache,
            &AtomicBool::new(false),
        )
        .unwrap();
        let outputs = rendered.outputs.len();
        let metadata = finish_page(rendered, true, None, vec![OutputPlanes::default(); outputs])
            .unwrap()
            .metadata;
        fs::remove_dir_all(dir).unwrap();
        let geometry = metadata.source_cleanup_geometry.expect("measured geometry");
        assert!(!geometry.vertical_ownership.is_empty());
    }

    #[test]
    fn monochrome_render_keeps_a_blue_rule_and_removes_a_black_rail() {
        let dir =
            std::env::temp_dir().join(format!("evb-scan-cleanup-chroma-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        let mut image = scan_primitives::RgbImage::new(1200, 800, [255; 3]);
        for y in 20..image.height() - 20 {
            for offset in 0..4 {
                image.set(12 + offset, y, [0; 3]);
                image.set(560 + offset, y, [0, 0, 192]);
            }
        }
        fs::write(&input, crate::io::png::encode_rgb(&image).unwrap()).unwrap();
        let mut page = Page {
            input_path: input,
            analysis_input_path: None,
            analysis_dpi: None,
            trusted_foreground_mask_path: None,
            trusted_mrc_background_path: None,
            source_page_index: 0,
            page_metadata_path: dir.join("page.json"),
            options: CleanupOptions {
                dpi: 150.0,
                layout: crate::LayoutMode::TwoPage,
                crop_content: false,
                match_page_size: false,
                ..CleanupOptions::default()
            },
            document_prior: None,
            detail_render_plan: None,
            pdf_page: None,
            alternate_input_path: None,
            alternate_view: None,
            outputs: Vec::new(),
        };
        for mode in [OutputMode::Grayscale, OutputMode::Bw] {
            page.options.output_mode = mode;
            let cache = request_cache();
            let cache = page_cache_for(&page, &cache).unwrap();
            let rendered = render_page(
                &page,
                PageRenderRequest::for_page(&page, CanvasScope::Page, true, None),
                &cache,
                &AtomicBool::new(false),
            )
            .unwrap();
            let raster = &rendered.outputs[0].image;
            let x = |source_x: usize| source_x * raster.width() / 600;
            let y = raster.height() / 2;
            assert!(raster.get(x(13), y) > 230, "{mode:?} kept the black rail");
            assert!(raster.get(x(561), y) < 128, "{mode:?} erased the blue rule");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn render_decode_bypasses_input_cache_while_analyze_retains_it() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-decode-cache-policy-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(32, 24, 240)).unwrap(),
        )
        .unwrap();
        let page = Page {
            input_path: input,
            analysis_input_path: None,
            analysis_dpi: None,
            trusted_foreground_mask_path: None,
            trusted_mrc_background_path: None,
            source_page_index: 0,
            page_metadata_path: dir.join("page.json"),
            options: CleanupOptions {
                output_mode: OutputMode::Color,
                ..CleanupOptions::default()
            },
            document_prior: None,
            detail_render_plan: None,
            pdf_page: None,
            alternate_input_path: None,
            alternate_view: None,
            outputs: Vec::new(),
        };
        let render_cache = request_cache();
        let render_page_cache = page_cache_for(&page, &render_cache).unwrap();
        decode_page_inputs(&page, &page.options, &render_page_cache, false, true).unwrap();
        let render_key =
            crate::cache::StageCacheKey::decoded(&render_page_cache.source, true, &page.options);
        assert!(render_cache
            .lock()
            .unwrap()
            .get::<crate::io::raster::DecodedRaster>(&render_key)
            .is_none());

        let analyze_cache = request_cache();
        let analyze_page_cache = page_cache_for(&page, &analyze_cache).unwrap();
        decode_page_inputs(&page, &page.options, &analyze_page_cache, true, true).unwrap();
        assert!(analyze_cache
            .lock()
            .unwrap()
            .get::<crate::io::raster::DecodedRaster>(&render_key)
            .is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn derived_geometry_guardrail_errors_are_too_large() {
        assert_eq!(
            map_analysis_error(crate::engine::render::AnalysisError::TooLarge(
                "Derived raster 100x100 exceeds cleanup guardrails".into(),
            ))
            .code,
            NativeErrorCode::TooLarge,
        );
        assert_eq!(
            map_analysis_error(crate::engine::render::AnalysisError::Invalid(
                "Derived content geometry must be finite".into(),
            ))
            .code,
            NativeErrorCode::InvalidRequest,
        );
        assert_eq!(
            map_analysis_error(crate::engine::render::AnalysisError::Invalid(
                "A request value mentions guardrails".into(),
            ))
            .code,
            NativeErrorCode::InvalidRequest,
        );
    }

    #[test]
    fn raster_io_errors_keep_their_code_and_page_context() {
        let path = Path::new("/tmp/missing-scan-cleanup-input.png");
        let metadata_error = NativeError::new(
            NativeErrorCode::Io,
            format!(
                "Unable to read scan-cleanup input for page 3 ({}): No such file or directory",
                path.display()
            ),
        );
        assert_eq!(metadata_error.code, NativeErrorCode::Io);
        assert!(metadata_error.message.contains("page 3"));
        assert!(metadata_error.message.contains(path.to_str().unwrap()));

        let io_error = map_raster_error(
            RasterReadError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No such file or directory",
            )),
            path,
            2,
        );
        assert_eq!(io_error.code, NativeErrorCode::Io);
        assert!(io_error.message.contains("page 3"));
        assert!(io_error.message.contains(path.to_str().unwrap()));

        let invalid_error = map_raster_error(
            RasterReadError::Invalid("invalid PNG signature".to_string()),
            path,
            2,
        );
        assert_eq!(invalid_error.code, NativeErrorCode::InvalidRequest);

        let too_large_error = map_raster_error(
            RasterReadError::TooLarge("input exceeds guardrails".to_string()),
            path,
            2,
        );
        assert_eq!(too_large_error.code, NativeErrorCode::TooLarge);
    }

    #[test]
    fn rgb_background_rejects_pgm_encoding() {
        let layers = MixedLayers {
            foreground_mask: BinaryImage::new(2, 1),
            foreground_alpha: None,
            background: GrayImage::new(2, 1, 127),
            color_background: Some(scan_primitives::RgbImage::new(2, 1, [1, 2, 3])),
            source_mrc: false,
        };
        let plan = LayerPlan {
            background_file: BackgroundFile::Pgm,
            background_width: 2,
            background_height: 1,
            background_dpi: 300.0,
            foreground_alpha_size: None,
            foreground_kind: LayeredForegroundKind::Stencil,
            foreground_dpi: None,
        };
        assert!(plan
            .background_plane(&layers)
            .encode()
            .unwrap_err()
            .contains("Pgm"));
    }

    #[test]
    fn gray_background_uses_pgm_encoding_for_pgm_paths() {
        let layers = MixedLayers {
            foreground_mask: BinaryImage::new(2, 1),
            foreground_alpha: None,
            background: GrayImage::new(2, 1, 127),
            color_background: None,
            source_mrc: false,
        };
        let plan = LayerPlan {
            background_file: BackgroundFile::Pgm,
            background_width: 2,
            background_height: 1,
            background_dpi: 300.0,
            foreground_alpha_size: None,
            foreground_kind: LayeredForegroundKind::Stencil,
            foreground_dpi: None,
        };
        let plane = plan.background_plane(&layers);
        let bytes = plane.encode().unwrap();
        let header = b"P5\n2 1\n255\n";
        assert!(bytes.starts_with(header));
        assert_eq!(&bytes[header.len()..], &[127, 127]);
    }

    #[test]
    fn placement_conversion_scales_dpi_limit_warning_from_base_dpi() {
        let source = GrayImage::new(240, 240, 240);
        let scale = 300.0 / 72.0;
        let options = CleanupOptions {
            dpi: 300.0,
            requested_render_dpi: Some(100.0 * scale),
            placement_scale: scale,
            output_mode: OutputMode::Bw,
            crop_content: false,
            ..CleanupOptions::default()
        };
        let mut metadata = crate::engine::render::clean_page(&source, &options, 0)
            .unwrap()
            .outputs
            .remove(0)
            .metadata;
        metadata.render_dpi = 600.0;
        metadata.raster_scale_limited = true;
        metadata.warning_events = vec![CleanupWarningEvent::RenderDpiLimited {
            applied_dpi_thousandths: quantize_decimal(300.0, 3),
            requested_dpi_thousandths: quantize_decimal(100.0 * scale, 3),
        }];
        report_in_placement_units(&mut metadata, &options);
        assert!((metadata.render_dpi - 144.0).abs() < 1e-6);
        assert_eq!(
            metadata.warning_events,
            vec![CleanupWarningEvent::RenderDpiLimited {
                applied_dpi_thousandths: quantize_decimal(72.0, 3),
                requested_dpi_thousandths: quantize_decimal(100.0, 3),
            }]
        );
    }

    struct CountingBytesSource {
        bytes: Vec<u8>,
        has_canonical_analysis: bool,
        read_gray_calls: std::sync::atomic::AtomicUsize,
        read_image_calls: std::sync::atomic::AtomicUsize,
    }

    impl CountingBytesSource {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes,
                has_canonical_analysis: false,
                read_gray_calls: std::sync::atomic::AtomicUsize::new(0),
                read_image_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn reset_counts(&self) {
            self.read_gray_calls.store(0, Ordering::SeqCst);
            self.read_image_calls.store(0, Ordering::SeqCst);
        }
    }

    impl PageRasterSource for CountingBytesSource {
        fn has(&self, raster: PageRaster) -> bool {
            match raster {
                PageRaster::Input => true,
                PageRaster::CanonicalAnalysis => self.has_canonical_analysis,
                PageRaster::TrustedForegroundMask | PageRaster::TrustedMrcBackground => false,
            }
        }

        fn analysis_is_input(&self) -> bool {
            self.has_canonical_analysis
        }

        fn input_is_ppm(&self) -> bool {
            raster::is_ppm_signature(&self.bytes)
        }

        fn input_may_have_chroma(&self, options: &CleanupOptions) -> Result<bool, NativeError> {
            raster::bytes_may_have_chroma(&self.bytes, options.max_pixels, options.max_dimension)
                .map_err(|error| map_raster_error(error, Path::new("in-memory"), 0))
        }

        fn read_image(
            &self,
            _raster: PageRaster,
            options: &CleanupOptions,
        ) -> Result<raster::DecodedRaster, NativeError> {
            self.read_image_calls.fetch_add(1, Ordering::SeqCst);
            raster::decode_image_bytes(&self.bytes, options.max_pixels, options.max_dimension)
                .map_err(|error| map_raster_error(error, Path::new("in-memory"), 0))
        }

        fn read_gray(
            &self,
            _raster: PageRaster,
            options: &CleanupOptions,
        ) -> Result<GrayImage, NativeError> {
            self.read_gray_calls.fetch_add(1, Ordering::SeqCst);
            raster::decode_gray_bytes(&self.bytes, options.max_pixels, options.max_dimension)
                .map_err(|error| map_raster_error(error, Path::new("in-memory"), 0))
        }

        fn read_foreground_selection(
            &self,
            _raster: PageRaster,
            _options: &CleanupOptions,
        ) -> Result<GrayImage, NativeError> {
            Err(invalid("no foreground selection in test source"))
        }

        fn read_detail_sources(
            &self,
            _options: &CleanupOptions,
        ) -> Result<DetailSourceRasters, NativeError> {
            Err(invalid("no detail sources in test source"))
        }
    }

    struct CaptureCompositeSink {
        kind: Option<&'static str>,
        dimensions: Option<(usize, usize)>,
        p5_bytes: Option<Vec<u8>>,
    }

    impl PlaneSink for CaptureCompositeSink {
        fn publish(&mut self, plane: &OutputPlane<'_>) -> Result<(), String> {
            if plane.role == PlaneRole::Composite {
                match &plane.pixels {
                    PlanePixels::Gray(image) => {
                        self.kind = Some("gray8");
                        self.dimensions = Some((image.width(), image.height()));
                        self.p5_bytes = Some(raster::encode_gray_pgm(image)?);
                    }
                    PlanePixels::Rgb(image) => {
                        self.kind = Some("rgb8");
                        self.dimensions = Some((image.width(), image.height()));
                    }
                    PlanePixels::Bilevel(image) => {
                        self.kind = Some("bilevel1");
                        self.dimensions = Some((image.width(), image.height()));
                    }
                }
            }
            Ok(())
        }

        fn discard(&mut self, _role: PlaneRole) {}
    }

    fn pinned_ocr_polarity_only_options(dpi: f64) -> CleanupOptions {
        CleanupOptions {
            dpi,
            source_dpi: Some(dpi),
            requested_render_dpi: Some(dpi),
            source_has_bilevel_layer: false,
            binarization: crate::BinarizationMode::Auto,
            thickness: 0,
            normalize_illumination: false,
            despeckle: false,
            despeckle_level: crate::DespeckleLevel::Normal,
            output_mode: OutputMode::Bw,
            ocr_mode: true,
            ocr_polarity_only: true,
            layout: crate::LayoutMode::Single,
            crop_content: false,
            match_page_size: false,
            margins_mm: Some(crate::MarginsMm {
                left_mm: 0.0,
                top_mm: 0.0,
                right_mm: 0.0,
                bottom_mm: 0.0,
            }),
            rotation: OrthogonalRotation::None,
            excluded: false,
            skip_blank_pages: false,
            ..CleanupOptions::default()
        }
    }

    fn make_printed_rgb_page(width: usize, height: usize, tinted: bool) -> RgbImage {
        let paper = if tinted {
            [248, 240, 224]
        } else {
            [242, 242, 242]
        };
        let ink = if tinted { [28, 22, 36] } else { [24, 24, 24] };
        let mut rgb = RgbImage::new(width, height, paper);
        for line in 0..16 {
            let top = height / 10 + line * (height / 20);
            for y in top..(top + 10).min(height - 20) {
                for x in (width / 10..width * 9 / 10).step_by(9) {
                    for dx in 0..5 {
                        if x + dx < width {
                            rgb.set(x + dx, y, ink);
                        }
                    }
                }
            }
        }
        rgb
    }

    fn make_dark_cover_with_faint_strokes(width: usize, height: usize) -> RgbImage {
        let mut rgb = RgbImage::new(width, height, [22, 24, 28]);
        // Bright white cover title glyphs.
        for line in 0..6 {
            let top = 120 + line * 64;
            for y in top..top + 18 {
                for x in (90..width - 90).step_by(24) {
                    for dx in 0..12 {
                        rgb.set(x + dx, y, [242, 240, 236]);
                    }
                }
            }
        }
        // Subtle mid-tone faint strokes below highlight peak.
        for y in 560..580 {
            for x in (140..width - 140).step_by(18) {
                for dx in 0..4 {
                    rgb.set(x + dx, y, [92, 92, 96]);
                }
            }
        }
        rgb
    }

    #[test]
    fn ocr_polarity_only_fast_path_matches_incumbent_across_fixtures() {
        let normal_rgb = raster::encode_rgb_ppm(&make_printed_rgb_page(600, 800, true)).unwrap();
        let normal_gray = raster::encode_rgb_ppm(&make_printed_rgb_page(600, 800, false)).unwrap();
        let dark_cover =
            raster::encode_rgb_ppm(&make_dark_cover_with_faint_strokes(600, 800)).unwrap();
        let blank_white =
            raster::encode_rgb_ppm(&RgbImage::new(600, 800, [255, 255, 255])).unwrap();
        let uniform_110 =
            raster::encode_rgb_ppm(&RgbImage::new(1200, 1600, [110, 110, 110])).unwrap();
        let mut edge_40 = RgbImage::new(1200, 1600, [240, 240, 240]);
        for y in 0..edge_40.height() {
            for x in 0..40 {
                edge_40.set(x, y, [0, 0, 0]);
            }
        }
        let edge_40_ppm = raster::encode_rgb_ppm(&edge_40).unwrap();

        let fixtures: [(&str, Vec<u8>, bool); 6] = [
            ("normal-rgb", normal_rgb, true),
            ("normal-gray", normal_gray, true),
            ("dark-cover-faint-strokes", dark_cover, false),
            ("blank-white", blank_white, false),
            ("uniform-110", uniform_110, false),
            ("edge-40-black-cols", edge_40_ppm, false),
        ];

        let options = pinned_ocr_polarity_only_options(300.0);
        for (label, ppm_bytes, expect_fast_return) in fixtures {
            let source = CountingBytesSource::new(ppm_bytes);
            let make_request = || PageRenderRequest {
                options: &options,
                source_page_index: 0,
                analysis_dpi: None,
                document_prior: None,
                detail_render_plan: None,
                canvas_scope: CanvasScope::Page,
                final_render: false,
                layer_destinations: false,
                page_ink_consistency: None,
            };

            let fast_cache = PageCache::new(
                request_cache(),
                crate::cache::SourceFingerprint::in_memory(0),
            );
            let fast = render_page_with_fast_path(
                &source,
                make_request(),
                &fast_cache,
                &AtomicBool::new(false),
                true,
            )
            .unwrap_or_else(|error| panic!("fast path failed for {label}: {error}"));
            let fast_gray_reads = source.read_gray_calls.load(Ordering::SeqCst);
            let fast_image_reads = source.read_image_calls.load(Ordering::SeqCst);
            assert_eq!(
                fast_gray_reads, 1,
                "{label} must decode gray-only first on eligible P6 request"
            );
            assert_eq!(
                fast_image_reads,
                usize::from(!expect_fast_return),
                "{label} unexpected RGB decode count (expect_fast_return={expect_fast_return})"
            );

            source.reset_counts();
            let incumbent_cache = PageCache::new(
                request_cache(),
                crate::cache::SourceFingerprint::in_memory(0),
            );
            let incumbent = render_page_with_fast_path(
                &source,
                make_request(),
                &incumbent_cache,
                &AtomicBool::new(false),
                false,
            )
            .unwrap_or_else(|error| panic!("incumbent path failed for {label}: {error}"));

            assert_eq!(fast.outputs.len(), 1, "{label} output count");
            assert_eq!(incumbent.outputs.len(), 1, "{label} incumbent output count");

            let fast_out = &fast.outputs[0];
            let inc_out = &incumbent.outputs[0];
            match label {
                "normal-rgb" | "normal-gray" => {
                    assert!(
                        fast_out.image.bilevel().is_none(),
                        "{label} must emit passthrough gray"
                    );
                    assert_eq!(fast_out.metadata.output_mode, OutputMode::Grayscale);
                }
                "dark-cover-faint-strokes" => {
                    let bilevel = fast_out
                        .image
                        .bilevel()
                        .expect("dark cover must emit inverted bilevel stencil");
                    assert!(bilevel.count_black() > 0);
                    assert_eq!(fast_out.metadata.output_mode, OutputMode::Bw);
                }
                "blank-white" | "uniform-110" | "edge-40-black-cols" => {
                    let bilevel = fast_out
                        .image
                        .bilevel()
                        .expect("fail-closed blank fixture must emit white bilevel raster");
                    assert_eq!(
                        bilevel.count_black(),
                        0,
                        "{label} must emit all-white fail-closed output"
                    );
                    assert_eq!(fast_out.metadata.output_mode, OutputMode::Bw);
                }
                other => panic!("unexpected fixture {other}"),
            }
            assert_eq!(
                fast_out.image, inc_out.image,
                "{label} CleanupRaster diverged"
            );
            assert_eq!(
                fast_out.metadata.skew_applied, inc_out.metadata.skew_applied,
                "{label} skewApplied diverged"
            );
            assert_eq!(
                fast_out.metadata.forward_transform, inc_out.metadata.forward_transform,
                "{label} forwardTransform diverged"
            );
            assert_eq!(
                fast_out.metadata.inverse_transform, inc_out.metadata.inverse_transform,
                "{label} inverseTransform diverged"
            );
            assert!(
                fast_out.metadata.inverse_transform.is_some(),
                "{label} must preserve explicit Some(inverseTransform)"
            );
            assert_eq!(
                fast_out.metadata.output_mode, inc_out.metadata.output_mode,
                "{label} outputMode diverged"
            );
            assert_eq!(
                (
                    fast_out.metadata.input_width,
                    fast_out.metadata.input_height,
                    fast_out.metadata.output_width,
                    fast_out.metadata.output_height,
                    fast_out.metadata.canvas_width,
                    fast_out.metadata.canvas_height,
                    fast_out.metadata.intrinsic_raster_width,
                    fast_out.metadata.intrinsic_raster_height,
                    fast_out.metadata.placement_offset_x,
                    fast_out.metadata.placement_offset_y,
                    fast_out.metadata.rotation,
                    fast_out.metadata.canvas_scope,
                ),
                (
                    inc_out.metadata.input_width,
                    inc_out.metadata.input_height,
                    inc_out.metadata.output_width,
                    inc_out.metadata.output_height,
                    inc_out.metadata.canvas_width,
                    inc_out.metadata.canvas_height,
                    inc_out.metadata.intrinsic_raster_width,
                    inc_out.metadata.intrinsic_raster_height,
                    inc_out.metadata.placement_offset_x,
                    inc_out.metadata.placement_offset_y,
                    inc_out.metadata.rotation,
                    inc_out.metadata.canvas_scope,
                ),
                "{label} geometry metadata diverged"
            );
            // Verify JSON serialization of both page and output metadata round-trips.
            let _ = serde_json::to_vec(&fast.metadata).expect("valid page metadata JSON");
            let fast_out_json =
                serde_json::to_value(&fast_out.metadata).expect("valid output metadata JSON");
            let inc_out_json =
                serde_json::to_value(&inc_out.metadata).expect("valid incumbent metadata JSON");
            assert_eq!(
                fast_out_json["inverseTransform"], inc_out_json["inverseTransform"],
                "{label} serialized inverseTransform diverged"
            );
            assert_eq!(
                fast_out_json["skewApplied"], inc_out_json["skewApplied"],
                "{label} serialized skewApplied diverged"
            );
            assert_eq!(
                fast_out_json["outputMode"], inc_out_json["outputMode"],
                "{label} serialized outputMode diverged"
            );

            // Publish through FinishedPage and compare P5 PGM bytes + plane kind/dimensions.
            let mut fast_finished =
                finish_page(fast, false, None, vec![OutputPlanes::default()]).unwrap();
            let mut inc_finished =
                finish_page(incumbent, false, None, vec![OutputPlanes::default()]).unwrap();
            let mut fast_sink = CaptureCompositeSink {
                kind: None,
                dimensions: None,
                p5_bytes: None,
            };
            let mut inc_sink = CaptureCompositeSink {
                kind: None,
                dimensions: None,
                p5_bytes: None,
            };
            fast_finished.outputs[0].publish(&mut fast_sink).unwrap();
            inc_finished.outputs[0].publish(&mut inc_sink).unwrap();
            assert_eq!(fast_sink.kind, inc_sink.kind, "{label} plane kind diverged");
            assert_eq!(
                fast_sink.dimensions, inc_sink.dimensions,
                "{label} plane dimensions diverged"
            );
            assert_eq!(
                fast_sink.p5_bytes, inc_sink.p5_bytes,
                "{label} P5 PGM bytes diverged"
            );
        }
    }

    #[test]
    fn ocr_polarity_only_fast_path_skips_png_and_ineligible_requests() {
        let rgb = make_printed_rgb_page(200, 240, true);
        let png_bytes = crate::io::png::encode_rgb(&rgb).unwrap();
        let ppm_bytes = raster::encode_rgb_ppm(&rgb).unwrap();
        let base_options = pinned_ocr_polarity_only_options(300.0);

        // PNG input stays on the incumbent path.
        let png_source = CountingBytesSource::new(png_bytes);
        let cache = PageCache::new(
            request_cache(),
            crate::cache::SourceFingerprint::in_memory(0),
        );
        render_page(
            &png_source,
            PageRenderRequest {
                options: &base_options,
                source_page_index: 0,
                analysis_dpi: None,
                document_prior: None,
                detail_render_plan: None,
                canvas_scope: CanvasScope::Page,
                final_render: false,
                layer_destinations: false,
                page_ink_consistency: None,
            },
            &cache,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(png_source.read_gray_calls.load(Ordering::SeqCst), 0);
        assert_eq!(png_source.read_image_calls.load(Ordering::SeqCst), 1);

        // Ineligible options/requests bypass the fast path.
        let mut rotated = base_options.clone();
        rotated.rotation = OrthogonalRotation::Clockwise90;
        let mut excluded = base_options.clone();
        excluded.excluded = true;
        let mut cropped = base_options.clone();
        cropped.render_crop = Some(crate::NormalizedRect {
            x: 0.1,
            y: 0.1,
            width: 0.5,
            height: 0.5,
            rotation: OrthogonalRotation::None,
        });
        for (label, options, final_render, has_canonical) in [
            ("rotated", rotated, false, false),
            ("excluded", excluded, false, false),
            ("render-crop", cropped, false, false),
            ("final-render", base_options.clone(), true, false),
            ("canonical-analysis", base_options.clone(), false, true),
        ] {
            let mut source = CountingBytesSource::new(ppm_bytes.clone());
            source.has_canonical_analysis = has_canonical;
            let eligible = is_ocr_polarity_only_fast_path_eligible(
                &source,
                &options,
                has_canonical.then_some(150.0),
                None,
                None,
                CanvasScope::Page,
                final_render,
                false,
                None,
            );
            assert!(!eligible, "{label} must not enter the L1 fast path");
        }
    }

    #[test]
    fn ocr_polarity_only_fast_path_preserves_validation_and_decode_errors() {
        let valid_ppm = raster::encode_rgb_ppm(&RgbImage::new(16, 16, [200, 200, 200])).unwrap();
        let truncated_ppm = b"P6\n16 16\n255\n\x00\x01\x02".to_vec();

        let mut bad_dpi = pinned_ocr_polarity_only_options(300.0);
        bad_dpi.dpi = 0.0;
        let mut small_pixels = pinned_ocr_polarity_only_options(300.0);
        small_pixels.max_pixels = 16;
        let mut small_dim = pinned_ocr_polarity_only_options(300.0);
        small_dim.max_dimension = 8;
        let ok_options = pinned_ocr_polarity_only_options(300.0);

        for (label, bytes, options, expected_code) in [
            (
                "invalid-dpi",
                valid_ppm.clone(),
                bad_dpi,
                NativeErrorCode::InvalidRequest,
            ),
            (
                "max-pixels",
                valid_ppm.clone(),
                small_pixels,
                NativeErrorCode::TooLarge,
            ),
            (
                "max-dimension",
                valid_ppm,
                small_dim,
                NativeErrorCode::TooLarge,
            ),
            (
                "truncated-p6",
                truncated_ppm,
                ok_options,
                NativeErrorCode::InvalidRequest,
            ),
        ] {
            let source = CountingBytesSource::new(bytes);
            let make_req = || PageRenderRequest {
                options: &options,
                source_page_index: 0,
                analysis_dpi: None,
                document_prior: None,
                detail_render_plan: None,
                canvas_scope: CanvasScope::Page,
                final_render: false,
                layer_destinations: false,
                page_ink_consistency: None,
            };
            let fast_err = render_page_with_fast_path(
                &source,
                make_req(),
                &PageCache::new(
                    request_cache(),
                    crate::cache::SourceFingerprint::in_memory(0),
                ),
                &AtomicBool::new(false),
                true,
            )
            .err()
            .unwrap_or_else(|| panic!("{label} must error on fast path"));
            let inc_err = render_page_with_fast_path(
                &source,
                make_req(),
                &PageCache::new(
                    request_cache(),
                    crate::cache::SourceFingerprint::in_memory(0),
                ),
                &AtomicBool::new(false),
                false,
            )
            .err()
            .unwrap_or_else(|| panic!("{label} must error on incumbent path"));

            let fast_code = fast_err
                .downcast_ref::<NativeError>()
                .map(|error| error.code);
            let inc_code = inc_err
                .downcast_ref::<NativeError>()
                .map(|error| error.code);
            assert_eq!(fast_code, Some(expected_code), "{label} fast error code");
            assert_eq!(
                inc_code,
                Some(expected_code),
                "{label} incumbent error code"
            );
        }
    }
}
