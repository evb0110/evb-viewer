//! In-process entry points for document jobs. Rasters live for one page.
//! Reconciliation retains only metadata and the measured candidate.
use crate::cache::{PageCache, SourceFingerprint};
use crate::engine::render::CleanupMetadata;
use crate::engine::{
    batch_reconciliation::ReconciliationCandidate,
    document_analysis::*,
    lossless_placement::{plan_lossless_page, record_source_preservation_json, PdfPageGeometry},
    page_statistics::*,
    page_workflow::*,
    resource_planning::request_cache,
};
use crate::ink_consistency::{DocumentInkPrior, DocumentInkSample, PageInkConsistencyContext};
use crate::protocol::manifest_v3::{
    validate_document_canvas, validate_page_options, CanvasScope, DocumentCanvas,
};
use crate::{io::raster, CleanupOptions};
use evb_native_support::{
    bounded_io::deserialize_json_slice, job::Host, NativeError, NativeErrorCode,
};
use scan_primitives::GrayImage;
use serde_json::Value;
use std::sync::atomic::AtomicBool;
type ResultJob<T> = Result<T, Box<dyn std::error::Error>>;
static RUNNING: AtomicBool = AtomicBool::new(false);

pub struct Page {
    pub index: usize,
    pub geometry: PdfPageGeometry,
    pub options: CleanupOptions,
    pub alternate: Option<AlternateView>,
    pub document_prior: Option<crate::split::DocumentPrior>,
}
pub struct Rasters<'a> {
    pub input: &'a [u8],
    pub analysis: Option<&'a [u8]>,
    pub mask: Option<&'a [u8]>,
    pub background: Option<&'a [u8]>,
}
impl<'a> Rasters<'a> {
    fn source(&self, index: usize) -> RequestRasters<'a> {
        RequestRasters {
            input: self.input,
            analysis: match self.analysis {
                None => AnalysisRaster::None,
                Some(a) if std::ptr::eq(a, self.input) => AnalysisRaster::Input,
                Some(a) => AnalysisRaster::Separate(a),
            },
            trusted_foreground_selection: self.mask,
            trusted_foreground_jbig2: false,
            trusted_mrc_background: self.background,
            detail_base_metadata: None,
            detail_base_source: None,
            detail_base_cleaned: None,
            source_page_index: index,
        }
    }
}
pub fn analyze(
    host: &impl Host,
    pages: &[Page],
    canvas: Option<DocumentCanvas>,
    mut raster: impl FnMut(&Page, bool) -> ResultJob<Vec<u8>>,
    mut progress: impl FnMut(usize) -> ResultJob<()>,
) -> ResultJob<Vec<Value>> {
    validate_document_canvas(canvas)?;
    let doc = AnalysisDocument {
        pages: pages
            .iter()
            .map(|p| AnalysisPage {
                document_prior: None,
                alternate_view: p.alternate.as_ref(),
                placement: Some((&p.geometry, &p.options)),
            })
            .collect(),
        document_canvas: canvas,
        preview: false,
    };
    let mut analyses = Vec::new();
    let mut completed = 0;
    loop {
        match next_analysis_step(&doc, &analyses)? {
            AnalysisStep::Finished(results) => {
                return results
                    .iter()
                    .map(|m| Ok(serde_json::to_value(m)?))
                    .collect()
            }
            AnalysisStep::Analyze(jobs) => {
                for job in jobs {
                    let page = &pages[job.index];
                    let alternate = job.view == AnalysisView::Alternate;
                    let options = if alternate {
                        &page
                            .alternate
                            .as_ref()
                            .ok_or("Missing alternate view")?
                            .options
                    } else {
                        &page.options
                    };
                    validate_page_options(options, page.index, false)?;
                    let key = format!(
                        "analysis-{}-{}-{}-{}",
                        canvas.is_some(),
                        page.index,
                        alternate,
                        job.rerun
                    );
                    let metadata = if let Some(bytes) = host.scratch(&key)? {
                        let (mut m, candidate): (PageResultMetadata, ReconciliationCandidate) =
                            serde_json::from_slice(&bytes)?;
                        candidate.restore(&mut m)?;
                        Some(m)
                    } else {
                        match raster(page, alternate) {
                            Ok(input) => {
                                let rasters = Rasters {
                                    input: &input,
                                    analysis: None,
                                    mask: None,
                                    background: None,
                                };
                                let (m, _) = classify_page(
                                    &rasters.source(page.index),
                                    options,
                                    page.index,
                                    CanvasScope::Document,
                                    job.document_prior,
                                    true,
                                    true,
                                    &page_cache(page.index),
                                    &RUNNING,
                                )?;
                                host.checkpoint(
                                    &key,
                                    &serde_json::to_vec(&(&m, ReconciliationCandidate::of(&m)))?,
                                )?;
                                Some(m)
                            }
                            Err(_) if alternate => None,
                            Err(error) => return Err(error),
                        }
                    };
                    analyses.push(PageAnalysis { job, metadata });
                    if !alternate && !job.rerun {
                        completed += 1;
                    }
                    progress(completed)?;
                }
            }
        }
    }
}

pub fn sample(
    options: &CleanupOptions,
    mask: &[u8],
    background_width: usize,
) -> ResultJob<Option<DocumentInkSample>> {
    if !ink_sample_eligible(
        options.output_mode,
        options.source_has_bilevel_layer,
        options.thickness,
    ) {
        return Ok(None);
    }
    let selection = raster::decode_foreground_selection_bytes(
        mask,
        false,
        options.max_pixels,
        options.max_dimension,
    )?;
    Ok(ink_sample_of(&selection, background_width))
}
pub fn calibrate(samples: &[Option<DocumentInkSample>]) -> Vec<Option<PageInkConsistencyContext>> {
    derive_page_ink_contexts_with_prior(
        samples,
        DocumentInkPrior::from_page_samples(samples.iter().flatten().copied()),
    )
}
#[derive(Default)]
pub struct Output {
    pub metadata: Value,
    pub planes: std::collections::BTreeMap<&'static str, Vec<u8>>,
}
fn name(role: PlaneRole) -> &'static str {
    match role {
        PlaneRole::Composite => "path",
        PlaneRole::Bilevel => "bilevelPath",
        PlaneRole::ForegroundMask => "foregroundMaskPath",
        PlaneRole::ForegroundAlpha => "foregroundAlphaPath",
        PlaneRole::Background => "backgroundPath",
        PlaneRole::PictureMask => "pictureMask",
        PlaneRole::TonePreservationAlpha => "tonePreservationAlpha",
    }
}
impl PlaneSink for Output {
    fn publish(&mut self, p: &OutputPlane<'_>) -> Result<(), String> {
        self.planes.insert(name(p.role), p.encode()?);
        Ok(())
    }
    fn discard(&mut self, role: PlaneRole) {
        self.planes.remove(name(role));
    }
}
#[derive(Clone, Copy, PartialEq)]
pub enum Destination {
    Preview,
    Pdf,
    Composite,
}
pub fn render(
    page: &Page,
    rasters: Rasters<'_>,
    analysis_dpi: Option<f64>,
    canvas: Option<DocumentCanvas>,
    ink: Option<PageInkConsistencyContext>,
    destination: Destination,
) -> ResultJob<(Value, Vec<Output>)> {
    let preview = destination == Destination::Preview;
    validate_document_canvas(canvas)?;
    validate_page_options(&page.options, page.index, preview)?;
    let rendered = render_page(
        &rasters.source(page.index),
        PageRenderRequest {
            options: &page.options,
            source_page_index: page.index,
            analysis_dpi,
            document_prior: page.document_prior,
            detail_render_plan: None,
            canvas_scope: CanvasScope::Document,
            final_render: !preview,
            layer_destinations: destination == Destination::Pdf,
            page_ink_consistency: ink,
        },
        &page_cache(page.index),
        &RUNNING,
    )?;
    let planes = vec![
        if destination != Destination::Pdf {
            OutputPlanes::default()
        } else {
            OutputPlanes {
                allow_pdf_placement: true,
                bilevel: true,
                background: Some(BackgroundFile::Ppm),
                foreground_mask: true,
                foreground_alpha: true,
                ..Default::default()
            }
        };
        rendered.outputs.len()
    ];
    let FinishedPage {
        mut metadata,
        outputs,
    } = finish_page(rendered, !preview, canvas, planes)?;
    plan_lossless_page(
        &mut metadata.outputs,
        &page.geometry,
        metadata.rotation_degrees,
        &page.options,
        canvas,
        preview,
    );
    let mut result = Vec::new();
    for mut output in outputs {
        let mut sink = Output::default();
        output.publish(&mut sink)?;
        let bytes = serde_json::to_vec(&output.result.metadata)?;
        sink.metadata = serde_json::from_slice(
            &record_source_preservation_json(&bytes, &page.geometry, &page.options)?
                .unwrap_or(bytes),
        )?;
        result.push(sink);
    }
    Ok((serde_json::to_value(metadata)?, result))
}
fn invalid(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message)
}
pub(crate) enum AnalysisRaster<'a> {
    None,
    Input,
    Separate(&'a [u8]),
}

/// One page's rasters as request attachments.
pub(crate) struct RequestRasters<'a> {
    pub(crate) input: &'a [u8],
    pub(crate) analysis: AnalysisRaster<'a>,
    pub(crate) trusted_foreground_selection: Option<&'a [u8]>,
    pub(crate) trusted_foreground_jbig2: bool,
    pub(crate) trusted_mrc_background: Option<&'a [u8]>,
    pub(crate) detail_base_metadata: Option<&'a [u8]>,
    pub(crate) detail_base_source: Option<&'a [u8]>,
    pub(crate) detail_base_cleaned: Option<&'a [u8]>,
    pub(crate) source_page_index: usize,
}

pub(crate) fn decode_raster<T>(
    source_page_index: usize,
    label: impl std::fmt::Display,
    bytes: &[u8],
    decode: impl FnOnce(&[u8]) -> Result<T, raster::RasterReadError>,
) -> Result<T, NativeError> {
    decode(bytes).map_err(|error| {
        NativeError::new(
            match error {
                raster::RasterReadError::Io(_) => NativeErrorCode::Io,
                raster::RasterReadError::Invalid(_) => NativeErrorCode::InvalidRequest,
                raster::RasterReadError::TooLarge(_) => NativeErrorCode::TooLarge,
            },
            format!(
                "Unable to read scan-cleanup raster for page {} ({label}): {error}",
                source_page_index.saturating_add(1),
            ),
        )
    })
}

impl RequestRasters<'_> {
    fn bytes(&self, raster: PageRaster) -> Result<&[u8], NativeError> {
        match (raster, &self.analysis) {
            (PageRaster::Input, _) | (PageRaster::CanonicalAnalysis, AnalysisRaster::Input) => {
                Some(self.input)
            }
            (PageRaster::CanonicalAnalysis, AnalysisRaster::Separate(bytes)) => Some(*bytes),
            (PageRaster::TrustedForegroundMask, _) => self.trusted_foreground_selection,
            (PageRaster::TrustedMrcBackground, _) => self.trusted_mrc_background,
            (PageRaster::CanonicalAnalysis, AnalysisRaster::None) => None,
        }
        .ok_or_else(|| invalid(format!("The cleanup job has no {raster:?} raster")))
    }

    fn decode<T>(
        &self,
        label: impl std::fmt::Display,
        bytes: &[u8],
        decode: impl FnOnce(&[u8]) -> Result<T, raster::RasterReadError>,
    ) -> Result<T, NativeError> {
        decode_raster(self.source_page_index, label, bytes, decode)
    }
}

impl PageRasterSource for RequestRasters<'_> {
    fn has(&self, raster: PageRaster) -> bool {
        self.bytes(raster).is_ok()
    }

    fn analysis_is_input(&self) -> bool {
        matches!(self.analysis, AnalysisRaster::Input)
    }

    fn input_is_ppm(&self) -> bool {
        self.bytes(PageRaster::Input)
            .is_ok_and(raster::is_ppm_signature)
    }

    fn input_may_have_chroma(&self, options: &CleanupOptions) -> Result<bool, NativeError> {
        self.decode("Input", self.bytes(PageRaster::Input)?, |bytes| {
            raster::bytes_may_have_chroma(bytes, options.max_pixels, options.max_dimension)
        })
    }

    fn read_image(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<raster::DecodedRaster, NativeError> {
        self.decode(format!("{raster:?}"), self.bytes(raster)?, |bytes| {
            raster::decode_image_bytes(bytes, options.max_pixels, options.max_dimension)
        })
    }

    fn read_gray(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError> {
        self.decode(format!("{raster:?}"), self.bytes(raster)?, |bytes| {
            raster::decode_gray_bytes(bytes, options.max_pixels, options.max_dimension)
        })
    }

    fn read_foreground_selection(
        &self,
        raster: PageRaster,
        options: &CleanupOptions,
    ) -> Result<GrayImage, NativeError> {
        self.decode(format!("{raster:?}"), self.bytes(raster)?, |bytes| {
            raster::decode_foreground_selection_bytes(
                bytes,
                self.trusted_foreground_jbig2,
                options.max_pixels,
                options.max_dimension,
            )
        })
    }

    fn read_detail_sources(
        &self,
        options: &CleanupOptions,
    ) -> Result<DetailSourceRasters, NativeError> {
        let (Some(metadata), Some(source)) = (self.detail_base_metadata, self.detail_base_source)
        else {
            return Err(invalid(
                "A detail render needs its base metadata and base source raster",
            ));
        };
        if metadata.len() > MAX_DETAIL_METADATA_BYTES {
            return Err(NativeError::new(
                NativeErrorCode::TooLarge,
                format!(
                    "Detail base metadata exceeds the {MAX_DETAIL_METADATA_BYTES}-byte admission ceiling"
                ),
            ));
        }
        let base_metadata: CleanupMetadata =
            deserialize_json_slice(metadata, "detail base metadata").map_err(|error| {
                if error.code == NativeErrorCode::TooLarge {
                    error
                } else {
                    invalid(format!("Invalid detail base metadata: {error}"))
                }
            })?;
        let image = |label: &str, bytes: &[u8]| {
            self.decode(label, bytes, |bytes| {
                raster::decode_image_bytes(bytes, options.max_pixels, options.max_dimension)
            })
        };
        Ok(DetailSourceRasters {
            base_metadata,
            base_source: image("detail base source", source)?,
            base_cleaned: self
                .detail_base_cleaned
                .map(|bytes| image("detail base cleaned", bytes))
                .transpose()?,
        })
    }
}

pub(crate) fn page_cache(source_page_index: usize) -> PageCache {
    // One request is one page, so its cache only ever holds that page's
    // stages; the render budget bounds it as it bounds a render manifest's.
    PageCache::new(
        request_cache(),
        SourceFingerprint::in_memory(source_page_index),
    )
}

#[path = "job_detail.rs"]
mod job_detail;
pub use job_detail::detail;
