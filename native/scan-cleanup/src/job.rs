//! In-process entry points for document jobs. Rasters live for one page.
//! Reconciliation retains only metadata and the measured candidate.
use crate::engine::render::CleanupMetadata;
use crate::engine::{
    batch_reconciliation::ReconciliationCandidate,
    document_analysis::*,
    lossless_placement::{plan_lossless_page, record_source_preservation_json, PdfPageGeometry},
    page_statistics::*,
    page_workflow::*,
};
use crate::ink_consistency::{DocumentInkPrior, DocumentInkSample, PageInkConsistencyContext};
use crate::protocol::manifest_v3::{
    validate_document_canvas, validate_page_options, CanvasScope, DocumentCanvas,
};
use crate::{io::raster, CleanupOptions};
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_stream, BatchOutput, BatchStep},
    bounded_io::deserialize_json_slice,
    job::{is_io_failure, Host},
    page_error, NativeError, NativeErrorCode, NativeErrorEnvelope,
};
use scan_primitives::parallel::{prelude::*, ThreadPool, ThreadPoolBuilder};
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
/// Page workers run on other threads, so their errors must be `Send`. Keep
/// each error's native code, such as `invalid-request` or `too-large`, which
/// the engine envelope reads from the error type.
pub fn sendable(error: Box<dyn std::error::Error>) -> NativeError {
    let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_error(error.as_ref());
    NativeError::new(code, message)
}

/// `raster` reads a page on this thread, `pixels` finishes it on the page's worker.
pub fn analyze<R: Send>(
    host: &impl Host,
    pages: &[Page],
    canvas: Option<DocumentCanvas>,
    isolate_pages: bool,
    mut raster: impl FnMut(&Page, bool) -> ResultJob<R>,
    pixels: impl Fn(R) -> ResultJob<Vec<u8>> + Sync + Send,
    mut progress: impl FnMut(usize) -> ResultJob<()>,
) -> ResultJob<Vec<Value>> {
    validate_document_canvas(canvas)?;
    for page in pages {
        if let Some(view) = &page.alternate {
            view.validate().map_err(invalid)?;
        }
    }
    // Excluded sheets neither render nor participate in reconciliation.
    // Keep result slots aligned with the source even in a lossless export.
    let original = pages;
    let pages = original
        .iter()
        .filter(|p| !p.options.excluded)
        .collect::<Vec<_>>();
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
        allow_failed_pages: isolate_pages,
    };
    let mut failed = std::collections::BTreeMap::new();
    let mut analyses = Vec::new();
    let mut completed = original.len() - pages.len();
    let cancel = host.cancel_flag();
    let cancel_ref = cancel.as_deref().unwrap_or(&RUNNING);
    let budget = decoded_batch_budget(host.memory_mb());
    loop {
        match next_analysis_step(&doc, &analyses)? {
            AnalysisStep::Finished(results) => {
                let mut results = results.into_iter();
                return original
                    .iter()
                    .map(|p| {
                        if p.options.excluded {
                            Ok(serde_json::json!({"excluded":true,"outputs":[]}))
                        } else {
                            let result = results.next().expect("one result per included sheet");
                            match result {
                                Some(m) => Ok(serde_json::to_value(m)?),
                                None => Ok(serde_json::json!({"inspectionError":failed[&p.index]})),
                            }
                        }
                    })
                    .collect();
            }
            AnalysisStep::Analyze(jobs) => {
                struct ClassifyWork<R> {
                    job: AnalysisJob,
                    key: String,
                    page_index: usize,
                    alternate: bool,
                    input: R,
                }
                struct ReadyItem {
                    job: AnalysisJob,
                    metadata: Option<Box<PageResultMetadata>>,
                    failure: Option<String>,
                }
                struct WorkedItem {
                    job: AnalysisJob,
                    checkpoint_key: Option<String>,
                    metadata: Option<Box<PageResultMetadata>>,
                    failure: Option<String>,
                }
                run_ordered_stream(
                    jobs,
                    || host.workers(),
                    budget,
                    cancel.as_deref(),
                    |job| -> ResultJob<BatchStep<ClassifyWork<R>, ReadyItem>> {
                        if cancel_ref.load(std::sync::atomic::Ordering::Relaxed) {
                            return Err(crate::engine::cancellation_error().into());
                        }
                        let page = pages[job.index];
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
                        validate_page_options(options, page.index, false)
                            .map_err(|error| page_error(page.index + 1, error.into()))?;
                        let key = format!(
                            "analysis-{}-{}-{}-{}",
                            canvas.is_some(),
                            page.index,
                            alternate,
                            job.rerun
                        );
                        if let Some(bytes) = host
                            .scratch(&key)
                            .map_err(evb_native_support::job::storage_error)?
                        {
                            let (mut m, candidate): (PageResultMetadata, ReconciliationCandidate) =
                                serde_json::from_slice(&bytes)?;
                            candidate.restore(&mut m)?;
                            Ok(BatchStep::Ready(ReadyItem {
                                job,
                                metadata: Some(Box::new(m)),
                                failure: None,
                            }))
                        } else {
                            match raster(page, alternate) {
                                Ok(input) => {
                                    let scale = options.dpi / 72.0;
                                    let unit = page.geometry.user_unit.unwrap_or(1.0);
                                    let w = (page.geometry.width_points * unit * scale)
                                        .round()
                                        .max(1.0)
                                        as u64;
                                    let h = (page.geometry.height_points * unit * scale)
                                        .round()
                                        .max(1.0)
                                        as u64;
                                    let weight =
                                        w.saturating_mul(h).saturating_mul(8).max(16 * 1024 * 1024);
                                    Ok(BatchStep::Work {
                                        input: ClassifyWork {
                                            job,
                                            key,
                                            page_index: job.index,
                                            alternate,
                                            input,
                                        },
                                        weight,
                                    })
                                }
                                Err(error)
                                    if is_io_failure(error.as_ref())
                                        || cancel_ref
                                            .load(std::sync::atomic::Ordering::Relaxed) =>
                                {
                                    Err(error)
                                }
                                Err(error) if alternate || isolate_pages => {
                                    Ok(BatchStep::Ready(ReadyItem {
                                        job,
                                        metadata: None,
                                        failure: (!alternate)
                                            .then(|| page_error(page.index + 1, error).to_string()),
                                    }))
                                }
                                Err(error) => Err(page_error(page.index + 1, error).into()),
                            }
                        }
                    },
                    |work, _| -> Result<WorkedItem, NativeError> {
                        if cancel_ref.load(std::sync::atomic::Ordering::Relaxed) {
                            return Err(crate::engine::cancellation_error());
                        }
                        let page = pages[work.page_index];
                        let input = match pixels(work.input) {
                            Ok(input) => input,
                            Err(error) if is_io_failure(error.as_ref()) => {
                                return Err(NativeError::new(
                                    NativeErrorCode::Io,
                                    error.to_string(),
                                ));
                            }
                            Err(_) if cancel_ref.load(std::sync::atomic::Ordering::Relaxed) => {
                                return Err(crate::engine::cancellation_error())
                            }
                            Err(error) if work.alternate || isolate_pages => {
                                return Ok(WorkedItem {
                                    job: work.job,
                                    checkpoint_key: None,
                                    metadata: None,
                                    failure: (!work.alternate)
                                        .then(|| page_error(page.index + 1, error).to_string()),
                                });
                            }
                            Err(error) => return Err(page_error(page.index + 1, error)),
                        };
                        let options = if work.alternate {
                            &page
                                .alternate
                                .as_ref()
                                .ok_or_else(|| {
                                    page_error(page.index + 1, "Missing alternate view".into())
                                })?
                                .options
                        } else {
                            &page.options
                        };
                        let rasters = Rasters {
                            input: &input,
                            analysis: None,
                            mask: None,
                            background: None,
                        };
                        let classified = classify_page(
                            &rasters.source(page.index),
                            options,
                            page.index,
                            CanvasScope::Document,
                            work.job.document_prior,
                            true,
                            true,
                            cancel_ref,
                        );
                        match classified {
                            Ok((m, _)) => Ok(WorkedItem {
                                job: work.job,
                                checkpoint_key: Some(work.key),
                                metadata: Some(Box::new(m)),
                                failure: None,
                            }),
                            Err(_) if cancel_ref.load(std::sync::atomic::Ordering::Relaxed) => {
                                Err(crate::engine::cancellation_error())
                            }
                            Err(error) if isolate_pages => Ok(WorkedItem {
                                job: work.job,
                                checkpoint_key: None,
                                metadata: None,
                                failure: (!work.alternate)
                                    .then(|| page_error(page.index + 1, error).to_string()),
                            }),
                            Err(error) => Err(page_error(page.index + 1, error)),
                        }
                    },
                    |_| 64 * 1024,
                    |outcome| -> ResultJob<()> {
                        let (job, checkpoint_key, metadata, failure) = match outcome {
                            BatchOutput::Ready(item) => {
                                (item.job, None, item.metadata, item.failure)
                            }
                            BatchOutput::Worked(item) => {
                                (item.job, item.checkpoint_key, item.metadata, item.failure)
                            }
                        };
                        if let Some(failure) = failure {
                            failed.insert(pages[job.index].index, failure);
                        }
                        if let (Some(key), Some(m)) = (checkpoint_key, metadata.as_deref()) {
                            host.checkpoint(
                                &key,
                                &serde_json::to_vec(&(m, ReconciliationCandidate::of(m)))?,
                            )?;
                        }
                        let alternate = job.view == AnalysisView::Alternate;
                        let rerun = job.rerun;
                        analyses.push(PageAnalysis {
                            job,
                            metadata: metadata.map(|m| *m),
                        });
                        if !alternate && !rerun {
                            completed += 1;
                        }
                        progress(completed)?;
                        Ok(())
                    },
                )?;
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
    render_cancellable(
        page,
        rasters,
        analysis_dpi,
        canvas,
        ink,
        destination,
        &RUNNING,
    )
}

pub fn render_cancellable(
    page: &Page,
    rasters: Rasters<'_>,
    analysis_dpi: Option<f64>,
    canvas: Option<DocumentCanvas>,
    ink: Option<PageInkConsistencyContext>,
    destination: Destination,
    is_canceled: &AtomicBool,
) -> ResultJob<(Value, Vec<Output>)> {
    if is_canceled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(crate::engine::cancellation_error().into());
    }
    let canvas = page.options.original_paper.or(canvas);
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
            tone_alpha_destination: false,
            page_ink_consistency: ink,
        },
        is_canceled,
    )?;
    if is_canceled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(crate::engine::cancellation_error().into());
    }
    let planes = vec![
        if destination != Destination::Pdf {
            OutputPlanes::default()
        } else {
            OutputPlanes {
                allow_pdf_placement: true,
                bilevel: true,
                background: Some(BackgroundFile::Netpbm),
                foreground_mask: true,
                foreground_alpha: true,
                raw_composite: true,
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
        if is_canceled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::engine::cancellation_error().into());
        }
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

/// A page can start parallel image operations even when it runs alone.
/// Isolate those operations only when the host limits the job to one worker.
#[derive(Default)]
pub struct PagePool(Option<ThreadPool>);

impl PagePool {
    pub fn map<T: Send, R: Send>(
        &mut self,
        items: Vec<T>,
        single_worker: bool,
        op: impl Fn(T) -> R + Sync + Send,
    ) -> ResultJob<Vec<R>> {
        if single_worker {
            let pool = match &self.0 {
                Some(pool) => pool,
                None => self.0.insert(
                    ThreadPoolBuilder::new()
                        .num_threads(1)
                        .thread_name(|_| "evb-scan-one".into())
                        .build()?,
                ),
            };
            return Ok(pool.install(|| items.into_iter().map(op).collect()));
        }
        if items.len() > 1 {
            Ok(items.into_par_iter().map(op).collect())
        } else {
            Ok(items.into_iter().map(op).collect())
        }
    }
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

pub use crate::engine::page_workflow::{BackgroundFile, OutputPlanes};

pub struct RenderPlan<'a> {
    pub source_page_index: usize,
    pub options: &'a CleanupOptions,
    pub rasters: Rasters<'a>,
    pub trusted_foreground_jbig2: bool,
    pub analysis_dpi: Option<f64>,
    pub document_prior: Option<crate::split::DocumentPrior>,
    pub canvas_scope: CanvasScope,
    pub document_canvas: Option<DocumentCanvas>,
    pub pdf_page: Option<PdfPageGeometry>,
    pub ink: Option<PageInkConsistencyContext>,
    pub final_render: bool,
    pub outputs: Vec<OutputPlanes>,
}

pub fn render_planes(plan: RenderPlan<'_>) -> ResultJob<(Value, Vec<Output>)> {
    let preview = !plan.final_render;
    validate_document_canvas(plan.document_canvas)?;
    validate_page_options(plan.options, plan.source_page_index, preview)?;
    if plan.document_canvas.is_none() && plan.options.match_page_size && !plan.options.ocr_mode {
        return Err(invalid("A matched page-size render requires a documentCanvas plan").into());
    }
    let mut source = plan.rasters.source(plan.source_page_index);
    source.trusted_foreground_jbig2 = plan.trusted_foreground_jbig2;
    let rendered = render_page(
        &source,
        PageRenderRequest {
            options: plan.options,
            source_page_index: plan.source_page_index,
            analysis_dpi: plan.analysis_dpi,
            document_prior: plan.document_prior,
            detail_render_plan: None,
            canvas_scope: plan.canvas_scope,
            final_render: plan.final_render,
            layer_destinations: OutputPlanes::take_layers(&plan.outputs),
            tone_alpha_destination: plan
                .outputs
                .iter()
                .any(|planes| planes.tone_preservation_alpha),
            page_ink_consistency: plan.ink,
        },
        &RUNNING,
    )?;
    let output_count = rendered.outputs.len();
    let planes = if plan.outputs.is_empty() {
        vec![OutputPlanes::default(); output_count]
    } else if plan.outputs.len() < output_count {
        return Err(invalid(format!(
            "Cleanup produced {output_count} pages but only {} output destinations were supplied",
            plan.outputs.len()
        ))
        .into());
    } else {
        plan.outputs[..output_count].to_vec()
    };
    let FinishedPage {
        mut metadata,
        outputs,
    } = finish_page(rendered, plan.final_render, plan.document_canvas, planes)?;
    if let Some(pdf_page) = &plan.pdf_page {
        plan_lossless_page(
            &mut metadata.outputs,
            pdf_page,
            metadata.rotation_degrees,
            plan.options,
            plan.document_canvas,
            preview,
        );
    }
    let mut result = Vec::with_capacity(outputs.len());
    for mut output in outputs {
        let mut sink = Output::default();
        output.publish(&mut sink)?;
        let bytes = serde_json::to_vec(&output.result.metadata)?;
        sink.metadata = if let Some(pdf_page) = &plan.pdf_page {
            serde_json::from_slice(
                &record_source_preservation_json(&bytes, pdf_page, plan.options)?.unwrap_or(bytes),
            )?
        } else {
            serde_json::from_slice(&bytes)?
        };
        result.push(sink);
    }
    Ok((serde_json::to_value(metadata)?, result))
}

pub struct AnalysisInput {
    pub source_page_index: usize,
    pub options: CleanupOptions,
    pub document_prior: Option<crate::split::DocumentPrior>,
    pub alternate: Option<AlternateView>,
    pub pdf_page: Option<PdfPageGeometry>,
}

pub fn analyze_pages(
    pages: &[AnalysisInput],
    canvas_scope: CanvasScope,
    document_canvas: Option<DocumentCanvas>,
    preview: bool,
    page_plan: bool,
    mut raster: impl FnMut(usize, bool) -> ResultJob<Option<Vec<u8>>>,
) -> ResultJob<Vec<Value>> {
    validate_document_canvas(document_canvas)?;
    for page in pages {
        if let Some(view) = &page.alternate {
            view.validate().map_err(invalid)?;
        }
    }
    let doc = AnalysisDocument {
        pages: pages
            .iter()
            .map(|p| AnalysisPage {
                document_prior: p.document_prior,
                alternate_view: p.alternate.as_ref(),
                placement: p.pdf_page.as_ref().map(|pdf| (pdf, &p.options)),
            })
            .collect(),
        document_canvas,
        preview,
        allow_failed_pages: false,
    };
    let mut analyses = Vec::new();
    loop {
        match next_analysis_step(&doc, &analyses)? {
            AnalysisStep::Finished(results) => {
                return results
                    .iter()
                    .map(|m| {
                        Ok(serde_json::to_value(
                            m.as_ref().expect("strict analysis has all pages"),
                        )?)
                    })
                    .collect();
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
                    validate_page_options(options, page.source_page_index, false)?;
                    let metadata = if let Some(input) = raster(job.index, alternate)? {
                        let rasters = Rasters {
                            input: &input,
                            analysis: None,
                            mask: None,
                            background: None,
                        };
                        let (m, _) = classify_page(
                            &rasters.source(page.source_page_index),
                            options,
                            page.source_page_index,
                            canvas_scope,
                            job.document_prior,
                            true,
                            page_plan,
                            &RUNNING,
                        )?;
                        Some(m)
                    } else if alternate {
                        None
                    } else {
                        return Err(invalid("Missing primary analysis input raster").into());
                    };
                    analyses.push(PageAnalysis { job, metadata });
                }
            }
        }
    }
}

#[path = "job_detail.rs"]
mod job_detail;
pub use job_detail::detail;

#[cfg(test)]
#[path = "job_tests.rs"]
mod tests;
