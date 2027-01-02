//! S9 native searchable-PDF OCR job orchestration.
//!
//! Runs existing-text selection, optional preflight (`selectOnly`), sparse PDF
//! source-DPI probing and rasterization, scan-cleanup preprocessing, `evb-ml`
//! orientation/layout/table analysis, `evb-ocr` recognition with `evb-ocr-policy`
//! quality decisions (early print, multilingual fusion, Syriac reread, bridged
//! column re-OCR, empty-replacement guard), D7 per-page scratch resume, and
//! batched incremental text-layer writing directly to scratch `"output"`.
mod deskew;
mod preprocess;
mod raster;
mod recognize;
#[cfg(not(target_family = "wasm"))]
mod suggest;
#[cfg(not(target_family = "wasm"))]
pub use suggest::LanguageEvidence;
#[cfg(not(target_family = "wasm"))]
pub(crate) use suggest::{inspect as suggest_language, scan as scan_language};

use evb_native_support::{job::Host, NativeError, NativeErrorCode};
use evb_ocr_policy::{
    layer::Layer,
    raster as policy_raster,
    recognition::{self, Options as PolicyRecognitionOptions},
    selection::{self, Policy as PolicySupersession, Request as PolicyPageRequest, Visibility},
};
use evb_pdf_page_ops::ocr_job::{
    write_searchable_pdf, OcrPdfSession, PageVisibility, StripHiddenText,
};
use recognize::{
    recognize_page_cpu, resume_early_print_page, ModelStore, PageCpuOutcome, PageRecognizeConfig,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    sync::Arc,
};

pub(crate) const CHECKPOINT_VERSION: u32 = 1;
const MAX_JOB_MESSAGES: usize = 10_000;
const MAX_SELECTION_ITEMS: usize = 100_000;
const MIN_RENDER_DPI: u32 = 72;
const MAX_RENDER_DPI: u32 = 1_200;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The per-page request and its embedded-image cap.
fn page_render_request(extraction: f64, measured: Option<f64>, explicit: bool) -> (f64, f64) {
    let extraction = if measured.is_none() && !explicit {
        policy_raster::extraction_dpi(None)
    } else {
        extraction
    };
    (extraction, policy_raster::page_dpi(extraction, measured))
}

#[test]
fn unmeasured_ocr_page_dpi_does_not_depend_on_other_pages() {
    // A low-density sibling (or a very high-density sibling) must not set
    // the resolution of a page without an embedded-raster measurement.
    for sibling_dpi in [96., 1200.] {
        let from_sibling = policy_raster::extraction_dpi(Some(sibling_dpi));
        assert_eq!(page_render_request(from_sibling, None, false), (300., 300.));
    }
    // A resumed job without the sibling, explicit choice, and measured page.
    assert_eq!(
        page_render_request(policy_raster::extraction_dpi(None), None, false),
        (300., 300.)
    );
    assert_eq!(page_render_request(200., None, true), (200., 200.));
    assert_eq!(page_render_request(600., Some(96.4), false), (600., 96.4));
}

/// Thread budget for one page or a set of concurrent pages. `evb-ml`
/// data-parallel loops would otherwise fan out on the process-wide Rayon pool,
/// so one worker would still run a recognition thread per core.
struct PageThreads {
    count: usize,
    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    pool: rayon::ThreadPool,
}

impl PageThreads {
    fn new(count: usize) -> Result<Self> {
        Ok(Self {
            count,
            #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
            pool: rayon::ThreadPoolBuilder::new()
                .num_threads(count)
                .thread_name(|index| format!("evb-ocr-page-{index}"))
                .build()?,
        })
    }

    fn run<R: Send>(&self, recognize: impl FnOnce(usize) -> R + Send) -> R {
        #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
        return self.pool.install(|| recognize(self.count));
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        recognize(self.count)
    }
}

#[cfg(not(target_family = "wasm"))]
fn stream_pages(lanes: usize, worker: impl Fn() + Sync, drive: impl FnOnce()) -> Result<()> {
    // One queue consumer per thread. A broadcast cannot be stolen by a
    // nested ML join, so that join cannot get stuck waiting for another page.
    // The driver stays on the caller and can keep feeding the queue.
    let threads = PageThreads::new(lanes)?;
    threads.pool.in_place_scope(|scope| {
        scope.spawn_broadcast(|_, _| worker());
        drive();
    });
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn streaming_pages_share_only_the_job_workers_with_nested_recognition() {
    let (tx, rx) = std::sync::mpsc::channel();
    stream_pages(
        2,
        || {
            let sample = || (rayon::current_num_threads(), std::thread::current().id());
            tx.send((sample(), rayon::join(sample, sample))).unwrap();
        },
        || {},
    )
    .unwrap();
    drop(tx);
    let pages: Vec<_> = rx.into_iter().collect();
    let workers: HashSet<_> = pages.iter().map(|((_, id), _)| *id).collect();
    assert_eq!(workers.len(), 2);
    for (page, (left, right)) in pages {
        for (count, id) in [page, left, right] {
            assert_eq!(count, 2);
            assert!(workers.contains(&id));
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum OcrQualityProfile {
    #[default]
    Balanced,
    Accurate,
    PoorScan,
}

impl OcrQualityProfile {
    fn as_policy_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Accurate => "accurate",
            Self::PoorScan => "poor-scan",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum OcrPreprocessingMode {
    Off,
    Clean,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum OcrSupersessionPolicy {
    #[default]
    MissingOnly,
    ReplaceEvb,
    ReplaceAll,
}

impl From<OcrSupersessionPolicy> for PolicySupersession {
    fn from(value: OcrSupersessionPolicy) -> Self {
        match value {
            OcrSupersessionPolicy::MissingOnly => Self::MissingOnly,
            OcrSupersessionPolicy::ReplaceEvb => Self::ReplaceEvb,
            OcrSupersessionPolicy::ReplaceAll => Self::ReplaceAll,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OcrPageRange {
    pub first_page: u32,
    pub last_page: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OcrPageRequest {
    pub page_number: u32,
    pub languages: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum OcrPageSelection {
    All {
        #[serde(default)]
        #[cfg_attr(test, ts(optional))]
        page_count: Option<u32>,
        languages: Vec<String>,
    },
    Range {
        first_page: u32,
        last_page: u32,
        languages: Vec<String>,
    },
    Ranges {
        ranges: Vec<OcrPageRange>,
        languages: Vec<String>,
    },
    Pages {
        pages: Vec<OcrPageRequest>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OcrOptions {
    pub pages: OcrPageSelection,
    /// Model codes corresponding 1-to-1 with `request.inputs[1..]`.
    pub models: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub render_dpi: Option<u32>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub quality_profile: Option<OcrQualityProfile>,
    /// Omitted skips scan-cleanup preprocessing; `off` runs polarity-only;
    /// `clean` runs full OCR scan cleanup.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub preprocessing_mode: Option<OcrPreprocessingMode>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub page_segmentation_mode: Option<u8>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub supersession_policy: Option<OcrSupersessionPolicy>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub replace_all_acknowledged: Option<bool>,
    /// Preflight mode: runs existing-text selection only (using `models: []`)
    /// and reports `outcome: "selected"` with `neededModels` and `optionalModels`
    /// or `outcome: "no-pages-to-process"` without recognizing or writing output.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub select_only: Option<bool>,
}

/// Writes finished pages of an `ocr-pages` job onto the PDF in `inputs[0]`.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OcrWriteOptions {
    /// The page of that PDF for each `page-N.json` in `inputs[1..]`.
    pub pages: Vec<u32>,
    pub supersession_policy: OcrSupersessionPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum OcrOutcome {
    Written,
    Recognized,
    Selected,
    NoPagesToProcess,
    NoTextRecognized,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum OcrDiagnosticSeverity {
    Info,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum OcrDiagnosticCode {
    #[serde(rename = "OCR_PREPROCESSING_UNAVAILABLE")]
    PreprocessingUnavailable,
    #[serde(rename = "OCR_PREPROCESSING_FAILED")]
    PreprocessingFailed,
    #[serde(rename = "OCR_PREPROCESSING_GEOMETRY_CHANGED")]
    PreprocessingGeometryChanged,
    #[serde(rename = "OCR_SOURCE_DPI_LIMITED")]
    SourceDpiLimited,
    #[serde(rename = "OCR_EXISTING_TEXT_SKIPPED")]
    ExistingTextSkipped,
    #[serde(rename = "OCR_EARLY_PRINT_UNAVAILABLE")]
    EarlyPrintUnavailable,
    #[serde(rename = "OCR_NO_TEXT_RECOGNIZED")]
    NoTextRecognized,
    /// The reader was not sure of the page as a whole.
    #[serde(rename = "OCR_LOW_CONFIDENCE")]
    LowConfidence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OcrDiagnostic {
    pub code: OcrDiagnosticCode,
    pub severity: OcrDiagnosticSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub page_number: Option<u32>,
}

fn nonzero(value: u32) -> Option<u32> {
    (value > 0).then_some(value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OcrReport {
    pub outcome: OcrOutcome,
    pub page_count: u32,
    pub requested_pages: u32,
    pub recognized_pages: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub no_text_pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub kept_pages: Option<u32>,
    pub needed_models: Vec<String>,
    pub optional_models: Vec<String>,
    pub errors: Vec<String>,
    pub diagnostics: Vec<OcrDiagnostic>,
    pub omitted_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub result_sha256: Option<String>,
}

/// Per-word quality snapshot saved inside each D7 page checkpoint
/// (`page-{n}.json`) so quality runners can inspect recognized text, boxes,
/// and confidences directly after a job finishes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrCheckpointWord {
    pub text: String,
    pub bbox: [f64; 4],
    pub confidence: f64,
}

/// D7 per-page scratch checkpoint persisted under `page-{n}.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrCheckpoint {
    pub version: u32,
    /// Revision of the reader. Pages of another reader are read again.
    #[serde(default)]
    pub recognizer: u32,
    pub page_number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<Layer>,
    pub text: String,
    #[serde(default)]
    pub words: Vec<OcrCheckpointWord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<OcrDiagnostic>,
}

#[derive(Clone, Copy, Debug, Default)]
struct PageOutcomes {
    kept_pages: u32,
    skipped_unreadable_pages: u32,
    no_text_pages: u32,
    failed_pages: u32,
}

struct MessageCollector<T> {
    items: Vec<T>,
    omitted: usize,
}

impl<T> Default for MessageCollector<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            omitted: 0,
        }
    }
}

impl<T> MessageCollector<T> {
    fn push(&mut self, item: T) {
        if self.items.len() < MAX_JOB_MESSAGES {
            self.items.push(item);
        } else {
            self.omitted += 1;
        }
    }

    fn extend(&mut self, items: impl IntoIterator<Item = T>) {
        for item in items {
            self.push(item);
        }
    }
}

fn invalid_request(message: impl Into<String>) -> Box<dyn Error> {
    Box::new(NativeError::new(
        NativeErrorCode::InvalidRequest,
        message.into(),
    ))
}

fn checkpoint_name(page_number: u32) -> String {
    format!("page-{page_number}.json")
}

/// Runs the S9 searchable-PDF OCR job against `host`.
pub fn run(host: &impl Host, options: &OcrOptions) -> Result<OcrReport> {
    recognize(host, options, true)
}

/// Without `writes`, the finished `page-N.json` files are left for an `ocr-write` job.
pub(crate) fn recognize(host: &impl Host, options: &OcrOptions, writes: bool) -> Result<OcrReport> {
    validate_options(host, options)?;

    let mut pdf = OcrPdfSession::open(host)?;
    let page_count = pdf.page_count();
    let requested = expand_selection(&options.pages, page_count)?;
    let requested_pages = u32::try_from(requested.len())
        .map_err(|_| invalid_request("Requested page count exceeds u32 range"))?;
    // Hosts display progress in requested pages. Writing the PDF adds no page.
    host.progress(0, requested_pages)?;

    let supersession_policy: PolicySupersession =
        options.supersession_policy.unwrap_or_default().into();
    let mut warnings = MessageCollector::<String>::default();
    let mut errors = MessageCollector::<String>::default();
    let mut diagnostics = MessageCollector::<OcrDiagnostic>::default();

    let (selected, mut outcomes) = run_existing_text_selection(
        &mut pdf,
        requested,
        supersession_policy,
        &mut warnings,
        &mut diagnostics,
    )?;

    if options.select_only == Some(true) {
        let (needed_models, optional_models) = collect_selection_models(&selected);
        host.progress(requested_pages, requested_pages)?;
        if selected.is_empty() {
            return Ok(build_empty_report(
                page_count,
                requested_pages,
                false,
                outcomes,
                warnings,
                errors,
                diagnostics,
            ));
        }
        let omitted_count =
            u32::try_from(warnings.omitted + diagnostics.omitted).unwrap_or(u32::MAX);
        return Ok(OcrReport {
            outcome: OcrOutcome::Selected,
            page_count,
            requested_pages,
            recognized_pages: 0,
            no_text_pages: None,
            kept_pages: nonzero(outcomes.kept_pages),
            needed_models,
            optional_models,
            errors: warnings.items,
            diagnostics: diagnostics.items,
            omitted_count,
            result_sha256: None,
        });
    }

    let had_target_pages = !selected.is_empty();
    let skipped_count = requested_pages.saturating_sub(selected.len() as u32);
    let mut completed = skipped_count;
    host.progress(completed, requested_pages)?;

    let mut accepted_pages: Vec<u32> = Vec::new();
    let mut pages_to_recognize: Vec<PolicyPageRequest> = Vec::new();

    for page in selected {
        if let Some(restored) = restore_checkpoint(host, page.page_number)? {
            diagnostics.extend(restored.diagnostics);
            if restored.layer.is_some() {
                accepted_pages.push(page.page_number);
            } else {
                outcomes.no_text_pages = outcomes.no_text_pages.saturating_add(1);
            }
            completed = completed.saturating_add(1);
            host.progress(completed, requested_pages)?;
        } else {
            pages_to_recognize.push(page);
        }
    }

    if !pages_to_recognize.is_empty() {
        let quality = options.quality_profile.unwrap_or_default();
        let policy_options = PolicyRecognitionOptions {
            quality_profile: Some(quality.as_policy_str().to_owned()),
            page_segmentation_mode: options.page_segmentation_mode,
        };
        let workers = host.workers().max(1);
        let config = PageRecognizeConfig {
            raster_bytes: evb_native_support::batch::decoded_batch_budget(host.memory_mb())
                / workers as u64,
            quality,
            preprocessing_mode: options.preprocessing_mode,
            policy_options,
        };

        // Load only models referenced by pages still needing recognition.
        let model_store = Arc::new(load_needed_models(
            host,
            &options.models,
            &pages_to_recognize,
        )?);

        // Probe physical source DPI per page unless an explicit render DPI was requested.
        let mut source_dpi_by_page = HashMap::new();
        let mut finest_source_dpi: Option<f64> = None;
        if options.render_dpi.is_none() {
            let default_dpi = policy_raster::extraction_dpi(None);
            for page in &pages_to_recognize {
                host.progress(completed, requested_pages)?;
                if let Ok(Some(dpi)) = pdf.page_source_dpi(page.page_number, default_dpi) {
                    source_dpi_by_page.insert(page.page_number, dpi);
                    finest_source_dpi = Some(finest_source_dpi.map_or(dpi, |cur| cur.max(dpi)));
                }
            }
        }
        let extraction_dpi =
            policy_raster::extraction_dpi(options.render_dpi.map(f64::from).or(finest_source_dpi));

        // Group pages stably by engine recipe key so warm recognizers stay hot.
        let ordered = order_pages_by_recipe(pages_to_recognize);

        // Per-page deterministic diagnostics/errors collected by page order so
        // streaming completion order never affects report ordering.
        let mut page_diags: BTreeMap<usize, Vec<OcrDiagnostic>> = BTreeMap::new();
        let mut page_errors: BTreeMap<usize, String> = BTreeMap::new();

        let prepare_page = |pdf: &mut OcrPdfSession<'_, _>, page: &PolicyPageRequest| {
            let (extraction_dpi, requested_page_dpi) = page_render_request(
                extraction_dpi,
                source_dpi_by_page.get(&page.page_number).copied(),
                options.render_dpi.is_some(),
            );
            let mut init_diags = Vec::new();
            if requested_page_dpi < extraction_dpi {
                init_diags.push(OcrDiagnostic {
                    code: OcrDiagnosticCode::SourceDpiLimited,
                    severity: OcrDiagnosticSeverity::Info,
                    page_number: Some(page.page_number),
                    message: format!(
                        "Requested {requested_page_dpi} DPI instead of {extraction_dpi} DPI to avoid upscaling the embedded page image"
                    ),
                });
            }
            let page_dpi = match pdf.bounded_page_dpi(page.page_number, requested_page_dpi) {
                Ok(Some(bounded)) if bounded < requested_page_dpi => {
                    init_diags.push(OcrDiagnostic {
                        code: OcrDiagnosticCode::SourceDpiLimited,
                        severity: OcrDiagnosticSeverity::Warning,
                        page_number: Some(page.page_number),
                        message: format!(
                            "Scaled OCR render from {requested_page_dpi} DPI to {bounded} DPI so page {} fits within the OCR raster limit",
                            page.page_number
                        ),
                    });
                    bounded
                }
                _ => requested_page_dpi,
            };
            let prepared = pdf
                .prepare_page_raster(page.page_number, page_dpi)
                .map_err(|err| err.to_string());
            (page_dpi, init_diags, prepared)
        };

        let mut finish_outcome = |ord_idx: usize,
                                  page: &PolicyPageRequest,
                                  mut init_diags: Vec<OcrDiagnostic>,
                                  result: std::result::Result<PageCpuOutcome, String>,
                                  pdf: &mut OcrPdfSession<'_, _>,
                                  page_threads: &PageThreads,
                                  completed: &mut u32|
         -> Result<()> {
            let mut current = result;
            // Handle rare host-dependent continuations (upsample re-render or lazy early-print model load).
            loop {
                match current {
                    Ok(PageCpuOutcome::Done(checkpoint)) => {
                        let bytes = serde_json::to_vec(&checkpoint)?;
                        host.checkpoint(&checkpoint_name(page.page_number), &bytes)?;
                        if !checkpoint.diagnostics.is_empty() {
                            page_diags.insert(ord_idx, checkpoint.diagnostics);
                        }
                        if checkpoint.layer.is_some() {
                            accepted_pages.push(page.page_number);
                        } else {
                            outcomes.no_text_pages = outcomes.no_text_pages.saturating_add(1);
                        }
                        break;
                    }
                    Ok(PageCpuOutcome::NeedsUpsample {
                        lifted_dpi,
                        detected_turn,
                    }) => {
                        current = match pdf.prepare_page_raster(page.page_number, lifted_dpi) {
                            Ok(prepared) => page_threads.run(|threads| {
                                for note in &mut init_diags {
                                    note.message.push_str(&format!(
                                        ". Reread at {lifted_dpi} DPI for small text"
                                    ));
                                }
                                recognize_page_cpu(
                                    page,
                                    prepared,
                                    lifted_dpi,
                                    1,
                                    detected_turn,
                                    std::mem::take(&mut init_diags),
                                    &config,
                                    &model_store,
                                    threads,
                                )
                            }),
                            Err(err) => Err(err.to_string()),
                        };
                    }
                    Ok(PageCpuOutcome::NeedsEarlyPrint(resume)) => {
                        ensure_early_print_loaded(host, &model_store, &resume.languages)?;
                        current = page_threads.run(|threads| {
                            resume_early_print_page(page, *resume, &config, &model_store, threads)
                        });
                    }
                    Err(err) => {
                        outcomes.failed_pages = outcomes.failed_pages.saturating_add(1);
                        page_errors.insert(ord_idx, format!("Page {}: {err}", page.page_number));
                        break;
                    }
                }
            }
            *completed = completed.saturating_add(1);
            host.progress(*completed, requested_pages)?;
            Ok(())
        };

        #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
        let use_streaming_pool = workers > 1 && ordered.len() > 1;
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        let use_streaming_pool = false;

        #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
        if use_streaming_pool {
            let lane_count = workers.min(ordered.len());
            // Driver continuations and pages admitted under a one-worker allowance
            // share this budget. Such a page is admitted only when nothing else runs.
            let one_thread = PageThreads::new(1)?;
            let (done_tx, done_rx) = std::sync::mpsc::channel::<(
                usize,
                &PolicyPageRequest,
                Vec<OcrDiagnostic>,
                std::result::Result<PageCpuOutcome, String>,
            )>();
            let cfg_ref = &config;
            let store_ref = &model_store;
            let ordered_ref = &ordered;
            let mut stream_res: Result<()> = Ok(());
            macro_rules! drive_stream {
                ($submit:expr) => {{
                    let submit = $submit;
                    let mut next_submit = 0usize;
                    let mut in_flight = 0usize;
                    while next_submit < ordered_ref.len() || in_flight > 0 {
                        while let Ok((ord_idx, page, init_diags, result)) = done_rx.try_recv() {
                            in_flight -= 1;
                            if let Err(err) = finish_outcome(
                                ord_idx,
                                page,
                                init_diags,
                                result,
                                &mut pdf,
                                &one_thread,
                                &mut completed,
                            ) {
                                stream_res = Err(err);
                                break;
                            }
                        }
                        if stream_res.is_err() {
                            break;
                        }
                        // Re-read the host allowance on every admission: Android lowers it
                        // mid-job under thermal pressure. Pages already admitted drain;
                        // new pages wait until the in-flight count is under the current cap.
                        let admit_cap = host.workers().clamp(1, lane_count);
                        if in_flight < admit_cap && next_submit < ordered_ref.len() {
                            if let Err(err) = host.progress(completed, requested_pages) {
                                stream_res = Err(Box::new(err));
                                break;
                            }
                            let ord_idx = next_submit;
                            let page = &ordered_ref[ord_idx];
                            let (page_dpi, init_diags, prepared) = prepare_page(&mut pdf, page);
                            submit(
                                ord_idx,
                                page,
                                page_dpi,
                                init_diags,
                                prepared,
                                admit_cap == 1,
                            );
                            next_submit += 1;
                            in_flight += 1;
                        } else if in_flight > 0 {
                            match done_rx.recv() {
                                Ok((ord_idx, page, init_diags, result)) => {
                                    in_flight -= 1;
                                    if let Err(err) = finish_outcome(
                                        ord_idx,
                                        page,
                                        init_diags,
                                        result,
                                        &mut pdf,
                                        &one_thread,
                                        &mut completed,
                                    ) {
                                        stream_res = Err(err);
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }};
            }

            #[cfg(not(target_family = "wasm"))]
            {
                use std::collections::VecDeque;
                use std::sync::{Condvar, Mutex};

                type QueuedPage<'a> = (
                    usize,
                    &'a PolicyPageRequest,
                    f64,
                    Vec<OcrDiagnostic>,
                    std::result::Result<evb_pdf_page_ops::ocr_job::PreparedOcrPageRaster, String>,
                    bool,
                );

                struct WorkQueue<T> {
                    items: VecDeque<T>,
                    closed: bool,
                }

                let queue = (
                    Mutex::new(WorkQueue::<QueuedPage<'_>> {
                        items: VecDeque::with_capacity(lane_count),
                        closed: false,
                    }),
                    Condvar::new(),
                );
                stream_pages(
                    lane_count,
                    || loop {
                        let item = {
                            let (lock, cv) = &queue;
                            let mut guard = lock.lock().expect("ocr queue lock poisoned");
                            loop {
                                if let Some(job) = guard.items.pop_front() {
                                    break Some(job);
                                }
                                if guard.closed {
                                    break None;
                                }
                                guard = cv.wait(guard).expect("ocr queue wait poisoned");
                            }
                        };
                        let Some((ord_idx, page, page_dpi, init_diags, prepared, one_worker)) =
                            item
                        else {
                            break;
                        };
                        let result = match prepared {
                            Ok(raster) => {
                                let recognize = |threads| {
                                    recognize_page_cpu(
                                        page,
                                        raster,
                                        page_dpi,
                                        0,
                                        None,
                                        init_diags.clone(),
                                        cfg_ref,
                                        store_ref,
                                        threads,
                                    )
                                };
                                // A host can lower the allowance to one while
                                // the original pool is still alive.
                                if one_worker {
                                    one_thread.run(recognize)
                                } else {
                                    recognize(1)
                                }
                            }
                            Err(err) => Err(err),
                        };
                        let _ = done_tx.send((ord_idx, page, init_diags, result));
                    },
                    || {
                        drive_stream!(|ord_idx,
                                       page,
                                       page_dpi,
                                       init_diags: Vec<OcrDiagnostic>,
                                       prepared,
                                       one_worker| {
                            let (lock, cv) = &queue;
                            let mut guard = lock.lock().expect("ocr queue lock poisoned");
                            guard.items.push_back((
                                ord_idx, page, page_dpi, init_diags, prepared, one_worker,
                            ));
                            cv.notify_one();
                        });

                        let (lock, cv) = &queue;
                        let mut guard = lock.lock().expect("ocr queue lock poisoned");
                        if stream_res.is_err() {
                            guard.items.clear();
                        }
                        guard.closed = true;
                        cv.notify_all();
                    },
                )?;
            }
            #[cfg(target_os = "wasi")]
            {
                rayon::in_place_scope(|scope| {
                    drive_stream!(|ord_idx,
                                   page,
                                   page_dpi,
                                   init_diags: Vec<OcrDiagnostic>,
                                   prepared,
                                   _one_worker: bool| {
                        let tx = done_tx.clone();
                        scope.spawn(move |_| {
                            let result = match prepared {
                                Ok(raster) => recognize_page_cpu(
                                    page,
                                    raster,
                                    page_dpi,
                                    0,
                                    None,
                                    init_diags.clone(),
                                    cfg_ref,
                                    store_ref,
                                    1,
                                ),
                                Err(err) => Err(err),
                            };
                            let _ = tx.send((ord_idx, page, init_diags, result));
                        });
                    });
                });
            }
            stream_res?;
        }

        if !use_streaming_pool {
            let page_threads = PageThreads::new(if ordered.len() == 1 { workers } else { 1 })?;
            for (ord_idx, page) in ordered.iter().enumerate() {
                host.progress(completed, requested_pages)?;
                let (page_dpi, init_diags, prepared) = prepare_page(&mut pdf, page);
                let result = match prepared {
                    Ok(raster) => page_threads.run(|threads| {
                        recognize_page_cpu(
                            page,
                            raster,
                            page_dpi,
                            0,
                            None,
                            init_diags.clone(),
                            &config,
                            &model_store,
                            threads,
                        )
                    }),
                    Err(err) => Err(err),
                };
                finish_outcome(
                    ord_idx,
                    page,
                    init_diags,
                    result,
                    &mut pdf,
                    &page_threads,
                    &mut completed,
                )?;
            }
        }

        for (_, diags) in page_diags {
            diagnostics.extend(diags);
        }
        for (_, err) in page_errors {
            errors.push(err);
        }
    }

    drop(pdf);

    if accepted_pages.is_empty() {
        host.progress(requested_pages, requested_pages)?;
        return Ok(build_empty_report(
            page_count,
            requested_pages,
            had_target_pages,
            outcomes,
            warnings,
            errors,
            diagnostics,
        ));
    }

    accepted_pages.sort_unstable();
    accepted_pages.dedup();
    let recognized_pages = u32::try_from(accepted_pages.len())
        .map_err(|_| invalid_request("Recognized page count exceeds u32 range"))?;

    let written = if !writes {
        None
    } else {
        Some(write_searchable_pdf(
            host,
            &accepted_pages,
            strip_hidden_mode(supersession_policy),
            |index| {
                let page_number = accepted_pages[index];
                let checkpoint = restore_checkpoint(host, page_number)?
                    .ok_or_else(|| format!("Missing OCR checkpoint for page {page_number}"))?;
                layer_bytes(checkpoint)
            },
        )?)
    };

    host.progress(requested_pages, requested_pages)?;

    let (completion_messages, omitted_count) =
        collect_completion_messages(warnings, errors, &diagnostics);
    Ok(OcrReport {
        outcome: if written.is_some() {
            OcrOutcome::Written
        } else {
            OcrOutcome::Recognized
        },
        page_count: written.as_ref().map_or(page_count, |(pages, _)| *pages),
        requested_pages,
        recognized_pages,
        no_text_pages: nonzero(outcomes.no_text_pages),
        kept_pages: nonzero(outcomes.kept_pages),
        needed_models: Vec::new(),
        optional_models: Vec::new(),
        errors: completion_messages,
        diagnostics: diagnostics.items,
        omitted_count,
        result_sha256: written.map(|(_, sha256)| sha256),
    })
}

fn layer_bytes(checkpoint: OcrCheckpoint) -> Result<Vec<u8>> {
    let layer = checkpoint.layer.ok_or_else(|| {
        format!(
            "Empty OCR checkpoint layer for page {}",
            checkpoint.page_number
        )
    })?;
    Ok(serde_json::to_vec(&layer)?)
}

/// Runs an `ocr-write` job: recognizes nothing. Only pages that this engine build read come here:
/// the host keeps no others for it.
#[cfg(not(target_family = "wasm"))]
pub fn write(host: &impl Host, options: &OcrWriteOptions) -> Result<OcrReport> {
    let finished = |index: usize| -> Result<OcrCheckpoint> {
        let len = host.input_len(index + 1)?;
        let mut bytes = vec![0; usize::try_from(len)?];
        host.read_at(index + 1, 0, &mut bytes)?;
        read_checkpoint(&bytes).ok_or_else(|| {
            invalid_request(format!("Unreadable finished page at input {}", index + 1))
        })
    };
    let requested_pages = u32::try_from(options.pages.len())?;
    host.progress(0, requested_pages)?;
    let mut diagnostics = MessageCollector::<OcrDiagnostic>::default();
    let mut outcomes = PageOutcomes::default();
    let mut with_text = Vec::new();
    for (index, &page) in options.pages.iter().enumerate() {
        let checkpoint = finished(index)?;
        diagnostics.extend(checkpoint.diagnostics.into_iter().map(|d| OcrDiagnostic {
            page_number: Some(page),
            ..d
        }));
        if checkpoint.layer.is_some() {
            with_text.push(index);
        } else {
            outcomes.no_text_pages += 1;
        }
    }
    let pages: Vec<u32> = with_text
        .iter()
        .map(|&index| options.pages[index])
        .collect();
    if pages.is_empty() {
        return Ok(build_empty_report(
            0,
            requested_pages,
            true,
            outcomes,
            MessageCollector::default(),
            MessageCollector::default(),
            diagnostics,
        ));
    }
    let (page_count, sha256) = write_searchable_pdf(
        host,
        &pages,
        strip_hidden_mode(options.supersession_policy.into()),
        |index| layer_bytes(finished(with_text[index])?),
    )?;
    host.progress(requested_pages, requested_pages)?;
    Ok(OcrReport {
        outcome: OcrOutcome::Written,
        page_count,
        requested_pages,
        recognized_pages: u32::try_from(pages.len())?,
        no_text_pages: nonzero(outcomes.no_text_pages),
        kept_pages: None,
        needed_models: Vec::new(),
        optional_models: Vec::new(),
        errors: Vec::new(),
        omitted_count: u32::try_from(diagnostics.omitted).unwrap_or(u32::MAX),
        diagnostics: diagnostics.items,
        result_sha256: Some(sha256),
    })
}

fn validate_options(host: &impl Host, options: &OcrOptions) -> Result<()> {
    if options.supersession_policy == Some(OcrSupersessionPolicy::ReplaceAll)
        && options.replace_all_acknowledged != Some(true)
    {
        return Err(invalid_request(
            "replace-all OCR requires replaceAllAcknowledged=true",
        ));
    }
    if let Some(dpi) = options.render_dpi {
        if !(MIN_RENDER_DPI..=MAX_RENDER_DPI).contains(&dpi) {
            return Err(invalid_request(format!(
                "renderDpi must be between {MIN_RENDER_DPI} and {MAX_RENDER_DPI}"
            )));
        }
    }
    if let Some(psm) = options.page_segmentation_mode {
        if !matches!(psm, 3..=11 | 13) {
            return Err(invalid_request("Unsupported OCR page segmentation mode"));
        }
    }
    for (idx, code) in options.models.iter().enumerate() {
        if code.is_empty() {
            return Err(invalid_request(
                "Model code in options.models cannot be empty",
            ));
        }
        host.input_len(idx + 1).map_err(|_| {
            invalid_request(format!(
                "Missing input resource for OCR model '{code}' at input index {}",
                idx + 1
            ))
        })?;
    }
    Ok(())
}

fn validate_languages(languages: &[String]) -> Result<()> {
    recognition::plan(languages).map_err(invalid_request)?;
    Ok(())
}

fn expand_selection(
    selection: &OcrPageSelection,
    page_count: u32,
) -> Result<Vec<PolicyPageRequest>> {
    if page_count == 0 {
        return Err(invalid_request("Source PDF has no pages"));
    }
    match selection {
        OcrPageSelection::All {
            page_count: requested_count,
            languages,
        } => {
            validate_languages(languages)?;
            let count = match requested_count {
                Some(0) => return Err(invalid_request("pages.pageCount must be at least 1")),
                Some(n) if *n > page_count => {
                    return Err(invalid_request(format!(
                        "pages: page {n} is outside the document, which has {page_count} {}",
                        if page_count == 1 { "page" } else { "pages" }
                    )));
                }
                Some(n) => *n,
                None => page_count,
            };
            Ok((1..=count)
                .map(|page_number| PolicyPageRequest {
                    page_number,
                    languages: languages.clone(),
                    ..Default::default()
                })
                .collect())
        }
        OcrPageSelection::Range {
            first_page,
            last_page,
            languages,
        } => {
            validate_languages(languages)?;
            if *first_page == 0 || *last_page < *first_page {
                return Err(invalid_request("Invalid OCR page range"));
            }
            if *last_page > page_count {
                return Err(invalid_request(format!(
                    "pages: page {last_page} is outside the document, which has {page_count} {}",
                    if page_count == 1 { "page" } else { "pages" }
                )));
            }
            Ok((*first_page..=*last_page)
                .map(|page_number| PolicyPageRequest {
                    page_number,
                    languages: languages.clone(),
                    ..Default::default()
                })
                .collect())
        }
        OcrPageSelection::Ranges { ranges, languages } => {
            validate_languages(languages)?;
            if ranges.is_empty() || ranges.len() > MAX_SELECTION_ITEMS {
                return Err(invalid_request("Invalid OCR page ranges count"));
            }
            let mut sorted = ranges.clone();
            for range in &sorted {
                if range.first_page == 0 || range.last_page < range.first_page {
                    return Err(invalid_request("Invalid OCR page range"));
                }
                if range.last_page > page_count {
                    return Err(invalid_request(format!(
                        "pages: page {} is outside the document, which has {page_count} {}",
                        range.last_page,
                        if page_count == 1 { "page" } else { "pages" }
                    )));
                }
            }
            sorted.sort_by_key(|r| (r.first_page, r.last_page));
            let mut merged: Vec<OcrPageRange> = Vec::with_capacity(sorted.len());
            for range in sorted {
                if let Some(prev) = merged.last_mut() {
                    if range.first_page <= prev.last_page.saturating_add(1) {
                        prev.last_page = prev.last_page.max(range.last_page);
                        continue;
                    }
                }
                merged.push(range);
            }
            let mut pages = Vec::new();
            for range in merged {
                for page_number in range.first_page..=range.last_page {
                    pages.push(PolicyPageRequest {
                        page_number,
                        languages: languages.clone(),
                        ..Default::default()
                    });
                }
            }
            Ok(pages)
        }
        OcrPageSelection::Pages { pages } => {
            if pages.is_empty() || pages.len() > MAX_SELECTION_ITEMS {
                return Err(invalid_request("pages must be a non-empty bounded array"));
            }
            let mut sorted = pages.clone();
            sorted.sort_by_key(|p| p.page_number);
            let mut prev = 0u32;
            let mut out = Vec::with_capacity(sorted.len());
            for page in sorted {
                if page.page_number == 0 {
                    return Err(invalid_request("Page numbers start at 1"));
                }
                if page.page_number == prev {
                    return Err(invalid_request(format!(
                        "pages lists page {} more than once",
                        page.page_number
                    )));
                }
                if page.page_number > page_count {
                    return Err(invalid_request(format!(
                        "pages: page {} is outside the document, which has {page_count} {}",
                        page.page_number,
                        if page_count == 1 { "page" } else { "pages" }
                    )));
                }
                validate_languages(&page.languages)?;
                prev = page.page_number;
                out.push(PolicyPageRequest {
                    page_number: page.page_number,
                    languages: page.languages,
                    ..Default::default()
                });
            }
            Ok(out)
        }
    }
}

fn run_existing_text_selection(
    pdf: &mut OcrPdfSession<'_, impl Host>,
    requested: Vec<PolicyPageRequest>,
    supersession_policy: PolicySupersession,
    warnings: &mut MessageCollector<String>,
    diagnostics: &mut MessageCollector<OcrDiagnostic>,
) -> Result<(Vec<PolicyPageRequest>, PageOutcomes)> {
    let page_numbers: Vec<u32> = requested.iter().map(|p| p.page_number).collect();
    let mut scans = HashMap::new();
    let mut replacements = HashMap::new();
    let mut visibility_map: HashMap<u32, Visibility> =
        match pdf.inspect_text_visibility(&page_numbers) {
            Ok(pages) => pages
                .into_iter()
                .map(|p: PageVisibility| {
                    if let Some(regions) = p.scans {
                        let target = if p.evb_ocr_layer {
                            &mut replacements
                        } else {
                            &mut scans
                        };
                        target.insert(p.page_number, regions);
                    }
                    (
                        p.page_number,
                        Visibility {
                            evb_ocr_layer: p.evb_ocr_layer,
                            painted_text: p.painted_text,
                            hidden_text: p.hidden_text,
                            uncertain: p.uncertain,
                            unsupported: p.unsupported,
                            image_coverage: p.image_coverage,
                            uncovered_scan: false,
                            replacement_text: None,
                            bitonal_image_coverage: p.bitonal_image_coverage,
                        },
                    )
                })
                .collect(),
            Err(error) => {
                warnings.push(format!(
                    "OCR text visibility inspection failed; using conservative defaults: {error}"
                ));
                HashMap::new()
            }
        };

    let mut texts = HashMap::new();
    let mut unreadable = HashMap::new();
    for (page, existing) in pdf
        .probe_page_texts_with_scans(&page_numbers, &scans)
        .unwrap_or_default()
    {
        if let Some(vis) = visibility_map.get_mut(&page) {
            vis.uncovered_scan = existing.uncovered_scan;
        }
        texts.insert(page, existing.text);
        if let Some(count) = existing.unreadable {
            unreadable.insert(page, count);
        }
    }

    // Probe painted-text suppression boxes only for candidate hybrid pages.
    let mut fresh_hybrid = Vec::new();
    let mut repeat_hybrid = Vec::new();
    for page in &requested {
        let Some(vis) = visibility_map.get(&page.page_number) else {
            continue;
        };
        let missing = unreadable.get(&page.page_number).copied();
        if !selection::needs_boxes(vis, missing) || vis.unsupported.is_some() {
            continue;
        }
        let Some(text) = texts.get(&page.page_number) else {
            continue;
        };
        if !selection::recognizes(supersession_policy, vis, text, missing, &page.languages) {
            continue;
        }
        // Hidden text that OCR replaces must not keep its new words away. On a
        // page that was not read whole, this also finds what the writer refuses.
        if vis.evb_ocr_layer || vis.hidden_text || vis.uncertain.is_some() {
            repeat_hybrid.push(page.page_number);
        } else {
            fresh_hybrid.push(page.page_number);
        }
    }

    let mut text_boxes = pdf
        .probe_painted_text_boxes(None, &fresh_hybrid, &HashMap::new())
        .unwrap_or_default()
        .boxes;

    let mut boxes_after_strip = |pages: &[u32]| -> Result<()> {
        let increment =
            pdf.strip_evb_ocr_increment(pages, strip_hidden_mode(supersession_policy))?;
        let painted = pdf.probe_painted_text_boxes(Some(&increment), pages, &replacements)?;
        text_boxes.extend(painted.boxes);
        for (n, text) in painted.beside_scan {
            if let Some(v) = visibility_map.get_mut(&n) {
                v.replacement_text = Some(text);
            }
        }
        Ok(())
    };
    if !repeat_hybrid.is_empty() && boxes_after_strip(&repeat_hybrid).is_err() {
        // A page that cannot be stripped is skipped, without the others.
        for &page in &repeat_hybrid {
            let _ = boxes_after_strip(&[page]);
        }
    }

    let mut selection_result = selection::select(selection::SelectionInput {
        pages: requested,
        supersession_policy,
        visibility: visibility_map,
        texts,
        unreadable,
        text_boxes,
    });

    let selected: Vec<u32> = selection_result
        .pages
        .iter()
        .map(|p| p.page_number)
        .collect();
    let mut annotation_boxes = pdf.probe_annotation_text_boxes(&selected);
    for page in &mut selection_result.pages {
        page.painted_text_boxes.extend(
            annotation_boxes
                .remove(&page.page_number)
                .unwrap_or_default(),
        );
    }

    let mut outcomes = PageOutcomes::default();
    for d in &selection_result.diagnostics {
        if d.severity == "info" {
            outcomes.kept_pages = outcomes.kept_pages.saturating_add(1);
        } else {
            outcomes.skipped_unreadable_pages = outcomes.skipped_unreadable_pages.saturating_add(1);
        }
    }

    warnings.extend(selection_result.warnings);
    diagnostics.extend(
        selection_result
            .diagnostics
            .into_iter()
            .map(|d| OcrDiagnostic {
                code: OcrDiagnosticCode::ExistingTextSkipped,
                severity: if d.severity == "info" {
                    OcrDiagnosticSeverity::Info
                } else {
                    OcrDiagnosticSeverity::Warning
                },
                message: d.message,
                page_number: Some(d.page_number),
            }),
    );

    Ok((selection_result.pages, outcomes))
}

fn strip_hidden_mode(policy: PolicySupersession) -> StripHiddenText {
    match policy {
        PolicySupersession::ReplaceAll => StripHiddenText::All,
        PolicySupersession::ReplaceEvb => StripHiddenText::EvbOnly,
        PolicySupersession::MissingOnly => StripHiddenText::EvbOnlyIfPresent,
    }
}

fn collect_selection_models(pages: &[PolicyPageRequest]) -> (Vec<String>, Vec<String>) {
    let mut needed = Vec::new();
    let mut needed_set = HashSet::new();
    let mut need_ita_old = false;
    let mut need_fra = false;
    let mut need_lat_dict = false;

    for page in pages {
        if let Ok(plan) = recognition::plan(&page.languages) {
            for pass in &plan.passes {
                for code in &pass.models {
                    if needed_set.insert(code.clone()) {
                        needed.push(code.clone());
                    }
                }
            }
            if plan.passes.len() == 1 && recognition::can_read_early_print(&page.languages) {
                need_ita_old = true;
                let single_fra =
                    plan.passes[0].languages.len() == 1 && plan.passes[0].languages[0] == "fra";
                if !single_fra {
                    need_fra = true;
                }
                if plan.passes[0].languages.iter().any(|l| l == "lat") {
                    need_lat_dict = true;
                }
            }
        }
    }

    let mut optional = Vec::new();
    for (want, code) in [
        (need_ita_old, "ita_old"),
        (need_fra, "fra"),
        (need_lat_dict, "lat_dictionary"),
    ] {
        if want && !needed_set.contains(code) {
            optional.push(code.to_owned());
        }
    }

    (needed, optional)
}

fn load_needed_models(
    host: &impl Host,
    model_names: &[String],
    pages: &[PolicyPageRequest],
) -> Result<ModelStore> {
    let (needed, _optional) = collect_selection_models(pages);
    let needed_set: HashSet<&str> = needed.iter().map(String::as_str).collect();
    let mut multi_pass_models: HashSet<String> = HashSet::new();
    for page in pages {
        if let Ok(plan) = recognition::plan(&page.languages) {
            if plan.passes.len() > 1 {
                for pass in plan.passes {
                    for code in pass.models {
                        multi_pass_models.insert(code);
                    }
                }
            }
        }
    }
    let mut available_inputs = HashMap::new();
    for (idx, code) in model_names.iter().enumerate() {
        available_inputs.entry(code.clone()).or_insert(idx + 1);
    }
    let store = ModelStore::new(available_inputs, host.cancel_flag());
    for (idx, code) in model_names.iter().enumerate() {
        if needed_set.contains(code.as_str()) && !store.has_model_entry(code) {
            let bytes = host.input(idx + 1)?;
            let lexicon = multi_pass_models
                .contains(code)
                .then(|| evb_ocr::read_lexicon(&bytes).map(Arc::new));
            // Parse the model and immediately release raw `.traineddata` bytes.
            let parsed = evb_ocr::Model::from_bytes(code, &bytes).ok();
            store.insert_model(code.clone(), parsed, lexicon);
            drop(bytes);
        }
    }
    Ok(store)
}

/// Lazily loads optional early-print models (`ita_old`, `fra`) and dictionary word lists
/// on the calling thread only when `early::signature` triggers on a page, releasing raw
/// `.traineddata` bytes immediately after parsing.
fn ensure_early_print_loaded(
    host: &impl Host,
    store: &ModelStore,
    languages: &[String],
) -> Result<()> {
    let single_fra = languages.len() == 1 && languages[0] == "fra";
    let mut model_codes: Vec<&str> = vec!["ita_old"];
    if !single_fra {
        model_codes.push("fra");
    }
    for code in model_codes {
        if !store.has_model_entry(code) {
            if let Some(input_idx) = store.input_index(code) {
                let bytes = host.input(input_idx)?;
                let parsed = evb_ocr::Model::from_bytes(code, &bytes).ok();
                store.insert_model(code.to_owned(), parsed, None);
                drop(bytes);
            }
        }
    }
    let mut dict_codes: Vec<&str> = languages
        .iter()
        .map(|code| {
            if code == "lat" {
                "lat_dictionary"
            } else {
                code.as_str()
            }
        })
        .collect();
    dict_codes.sort_unstable();
    dict_codes.dedup();
    for dict_code in dict_codes {
        if !store.has_early_word_list(dict_code) {
            if let Some(input_idx) = store.input_index(dict_code) {
                let bytes = host.input(input_idx)?;
                let words = evb_ocr::read_word_list(&bytes);
                drop(bytes);
                store.insert_early_word_list(dict_code.to_owned(), words);
            }
        }
    }
    Ok(())
}

fn restore_checkpoint(host: &impl Host, page_number: u32) -> Result<Option<OcrCheckpoint>> {
    let Some(bytes) = host.scratch(&checkpoint_name(page_number))? else {
        return Ok(None);
    };
    Ok(read_checkpoint(&bytes)
        .filter(|c| c.recognizer == evb_ocr::REVISION && c.page_number == page_number))
}

fn read_checkpoint(bytes: &[u8]) -> Option<OcrCheckpoint> {
    serde_json::from_slice::<OcrCheckpoint>(bytes)
        .ok()
        .filter(|c| c.version == CHECKPOINT_VERSION)
}

fn order_pages_by_recipe(pages: Vec<PolicyPageRequest>) -> Vec<PolicyPageRequest> {
    if pages.len() <= 1 {
        return pages;
    }
    let mut groups: BTreeMap<Vec<String>, Vec<PolicyPageRequest>> = BTreeMap::new();
    let mut order: Vec<Vec<String>> = Vec::new();
    for page in pages {
        let key = recognition::plan(&page.languages)
            .map(|plan| {
                plan.passes
                    .into_iter()
                    .flat_map(|p| p.models)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|_| page.languages.clone());
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(page);
    }
    let mut out = Vec::new();
    for key in order {
        if let Some(group) = groups.remove(&key) {
            out.extend(group);
        }
    }
    out
}

fn collect_completion_messages(
    warnings: MessageCollector<String>,
    errors: MessageCollector<String>,
    diagnostics: &MessageCollector<OcrDiagnostic>,
) -> (Vec<String>, u32) {
    let omitted_messages = warnings.omitted + errors.omitted;
    let omitted_total = omitted_messages + diagnostics.omitted;
    let mut messages = warnings.items;
    messages.extend(errors.items);
    if omitted_messages > 0 {
        messages.push(format!(
            "{omitted_messages} OCR diagnostic message(s) omitted from the completion payload"
        ));
    }
    (messages, u32::try_from(omitted_total).unwrap_or(u32::MAX))
}

fn build_empty_report(
    page_count: u32,
    requested_pages: u32,
    had_target_pages: bool,
    outcomes: PageOutcomes,
    warnings: MessageCollector<String>,
    errors: MessageCollector<String>,
    diagnostics: MessageCollector<OcrDiagnostic>,
) -> OcrReport {
    // Per-page outcomes are counted independently of the bounded diagnostic list, so capping
    // diagnostics at MAX_JOB_MESSAGES can neither hide a no-text/unreadable page nor produce a
    // false NoPagesToProcess when any page lacks a proven existing-text outcome.
    let no_warnings = warnings.items.is_empty() && warnings.omitted == 0;
    let no_errors = errors.items.is_empty() && errors.omitted == 0;
    let all_known_kept = !had_target_pages
        && outcomes.kept_pages == requested_pages
        && outcomes.skipped_unreadable_pages == 0
        && outcomes.no_text_pages == 0
        && outcomes.failed_pages == 0
        && no_warnings
        && no_errors;
    let no_page_errors =
        outcomes.failed_pages == 0 && outcomes.skipped_unreadable_pages == 0 && no_errors;
    let all_accounted_no_text = outcomes.no_text_pages > 0
        && outcomes.kept_pages.saturating_add(outcomes.no_text_pages) == requested_pages;
    let (completion_messages, omitted_count) =
        collect_completion_messages(warnings, errors, &diagnostics);

    if all_known_kept {
        return OcrReport {
            outcome: OcrOutcome::NoPagesToProcess,
            page_count,
            requested_pages,
            recognized_pages: 0,
            no_text_pages: None,
            kept_pages: nonzero(outcomes.kept_pages),
            needed_models: Vec::new(),
            optional_models: Vec::new(),
            errors: Vec::new(),
            diagnostics: diagnostics.items,
            omitted_count,
            result_sha256: None,
        };
    }

    if no_page_errors && all_accounted_no_text {
        return OcrReport {
            outcome: OcrOutcome::NoTextRecognized,
            page_count,
            requested_pages,
            recognized_pages: 0,
            no_text_pages: nonzero(outcomes.no_text_pages),
            kept_pages: nonzero(outcomes.kept_pages),
            needed_models: Vec::new(),
            optional_models: Vec::new(),
            errors: Vec::new(),
            diagnostics: diagnostics.items,
            omitted_count,
            result_sha256: None,
        };
    }

    OcrReport {
        outcome: OcrOutcome::Failed,
        page_count,
        requested_pages,
        recognized_pages: 0,
        no_text_pages: nonzero(outcomes.no_text_pages),
        kept_pages: nonzero(outcomes.kept_pages),
        needed_models: Vec::new(),
        optional_models: Vec::new(),
        errors: if completion_messages.is_empty() {
            vec!["No page was recognized".to_owned()]
        } else {
            completion_messages
        },
        diagnostics: diagnostics.items,
        omitted_count,
        result_sha256: None,
    }
}

#[test]
fn an_unreadable_page_after_a_full_list_of_pages_with_text_is_reported() {
    let report = |last_is_unreadable: bool| {
        let mut warnings = MessageCollector::default();
        let mut diagnostics = MessageCollector::default();
        let pages = MAX_JOB_MESSAGES as u32 + 1;
        for page in 1..=pages {
            let is_unreadable = last_is_unreadable && page == pages;
            let message = format!("Skipped page {page}");
            if is_unreadable {
                warnings.push(message.clone());
            }
            diagnostics.push(OcrDiagnostic {
                code: OcrDiagnosticCode::ExistingTextSkipped,
                severity: if is_unreadable {
                    OcrDiagnosticSeverity::Warning
                } else {
                    OcrDiagnosticSeverity::Info
                },
                message,
                page_number: Some(page),
            });
        }
        let errors = MessageCollector::default();
        let outcomes = PageOutcomes {
            kept_pages: if last_is_unreadable { pages - 1 } else { pages },
            skipped_unreadable_pages: u32::from(last_is_unreadable),
            no_text_pages: 0,
            failed_pages: 0,
        };
        let report =
            build_empty_report(pages, pages, false, outcomes, warnings, errors, diagnostics);
        assert_eq!(report.omitted_count, 1);
        report
    };
    assert_eq!(report(false).outcome, OcrOutcome::NoPagesToProcess);
    let unreadable = report(true);
    assert_eq!(unreadable.outcome, OcrOutcome::Failed);
    assert_eq!(unreadable.errors, ["Skipped page 10001"]);
}

#[test]
fn empty_report_tracks_page_outcomes_beyond_the_diagnostic_cap() {
    // 10,000 kept pages fill the diagnostic collector before a 10,001st page yields no text.
    // Even though OCR_NO_TEXT_RECOGNIZED is omitted from `diagnostics`, per-page counters still
    // classify the run as NoTextRecognized with no_text_pages == 1 and never NoPagesToProcess.
    let mut diagnostics = MessageCollector::default();
    let kept = MAX_JOB_MESSAGES as u32;
    for page in 1..=kept {
        diagnostics.push(OcrDiagnostic {
            code: OcrDiagnosticCode::ExistingTextSkipped,
            severity: OcrDiagnosticSeverity::Info,
            message: format!("Skipped page {page}"),
            page_number: Some(page),
        });
    }
    diagnostics.push(OcrDiagnostic {
        code: OcrDiagnosticCode::NoTextRecognized,
        severity: OcrDiagnosticSeverity::Warning,
        message: "No text was recognized on the page".into(),
        page_number: Some(kept + 1),
    });
    assert!(
        !diagnostics
            .items
            .iter()
            .any(|d| d.code == OcrDiagnosticCode::NoTextRecognized),
        "setup must overflow the diagnostic cap"
    );
    let report = build_empty_report(
        kept + 1,
        kept + 1,
        true,
        PageOutcomes {
            kept_pages: kept,
            skipped_unreadable_pages: 0,
            no_text_pages: 1,
            failed_pages: 0,
        },
        MessageCollector::default(),
        MessageCollector::default(),
        diagnostics,
    );
    assert_eq!(report.outcome, OcrOutcome::NoTextRecognized);
    assert_eq!(report.no_text_pages, Some(1));
    assert_eq!(report.kept_pages, Some(kept));
    assert_eq!(report.omitted_count, 1);

    // An unaccounted page (kept_pages < requested_pages) must never yield NoPagesToProcess.
    let unaccounted = build_empty_report(
        2,
        2,
        false,
        PageOutcomes {
            kept_pages: 1,
            skipped_unreadable_pages: 0,
            no_text_pages: 0,
            failed_pages: 0,
        },
        MessageCollector::default(),
        MessageCollector::default(),
        MessageCollector::default(),
    );
    assert_eq!(unaccounted.outcome, OcrOutcome::Failed);

    // A skipped unreadable page alongside a no-text page must fail rather than hide the skip.
    let mixed_unreadable = build_empty_report(
        2,
        2,
        true,
        PageOutcomes {
            kept_pages: 0,
            skipped_unreadable_pages: 1,
            no_text_pages: 1,
            failed_pages: 0,
        },
        MessageCollector::default(),
        MessageCollector::default(),
        MessageCollector::default(),
    );
    assert_eq!(mixed_unreadable.outcome, OcrOutcome::Failed);
    assert_eq!(mixed_unreadable.no_text_pages, Some(1));
}
