//! Browser entry for the scan-cleanup engine, built for `wasm32-unknown-unknown`
//! and, with threads, for `wasm32-wasip1-threads`.
//!
//! A request frame carries a versioned JSON request and the page's rasters as
//! role-tagged attachments; the result frame carries the page's metadata JSON,
//! the operation's details JSON, and each output's metadata and planes. Every
//! operation runs the same cores the CLI runs: `render_page` and `finish_page`
//! for a render, `classify_page` for one page analysis, and
//! `next_analysis_step` for the document sequence an analyze manifest runs
//! between its pages. The CLI then publishes files; this entry returns the
//! same bytes in the result frame instead, so a page with the same rasters and
//! options comes out byte-identical on either platform. Manifests, staging and
//! file publication stay in the native CLI.
//!
//! The `wasm32-unknown-unknown` module is single-threaded: Rayon runs on the
//! calling thread. The `wasm32-wasip1-threads` module runs each request on a
//! Rayon pool of host threads (see `threads`). Either way a request cannot be
//! cancelled once it has entered the engine; the host stops work by
//! terminating the worker that owns the instance.

use crate::cache::{ByteLru, PageCache, Sha256, SourceFingerprint};
use crate::engine::batch_reconciliation::ReconciliationCandidate;
use crate::engine::document_analysis::{
    next_analysis_step, AlternateView, AnalysisDocument, AnalysisJob, AnalysisPage, AnalysisStep,
    PageAnalysis,
};
use crate::engine::lossless_placement::{
    plan_lossless_page, record_source_preservation_json, PdfPageGeometry,
};
use crate::engine::output_geometry::{
    place_metadata_on_document_canvas, plan_document_canvas_placements,
};
use crate::engine::page_statistics::{
    derive_page_ink_contexts_with_prior, ink_sample_eligible, ink_sample_of,
};
use crate::engine::page_workflow::{
    classify_page, finish_page, render_page, DetailSourceRasters, FinishedPage, OutputPlane,
    OutputPlanes, PageRaster, PageRasterSource, PageRenderRequest, PageResultMetadata, PlaneFile,
    PlanePixels, PlaneRole, PlaneSink, MAX_DETAIL_METADATA_BYTES,
};
use crate::engine::render::CleanupMetadata;
use crate::engine::resource_planning::request_cache;
use crate::ink_consistency::{DocumentInkPrior, DocumentInkSample};
use crate::io::raster;
use crate::protocol::manifest_v3::{
    validate_document_canvas, validate_matched_canvas_plan, validate_page_options, AnalysisPurpose,
    CanvasScope, DetailRenderGeometry, DocumentCanvas, Operation, PageAdmission, RenderMode,
    ResolvedDocumentInkPrior, MAX_MANIFEST_BYTES, MAX_MANIFEST_PAGES_PER_BATCH,
};
use crate::split::DocumentPrior;
use crate::{CleanupOptions, OutputMode};
use evb_native_support::{
    bounded_io::{deserialize_bounded_vec, deserialize_json_slice},
    wasm_request_allocation::WASM_MAX_BUFFER_BYTES,
    NativeError, NativeErrorCode,
};
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
use evb_native_support::{
    wasm_request_allocation::{WasmRequestAllocation, WASM_REQUEST_ALLOCATION_ABI_VERSION},
    NativeErrorEnvelope,
};
use scan_primitives::{BinaryImage, GrayImage};
use serde::{Deserialize, Serialize};
#[cfg(any(
    not(target_os = "wasi"),
    test,
    all(target_family = "wasm", feature = "wasm-exports")
))]
use std::cell::RefCell;
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
use std::slice;
#[cfg(target_os = "wasi")]
use std::sync::OnceLock;
use std::{
    error::Error,
    sync::{atomic::AtomicBool, Arc, Mutex},
};

// Stable Rust exposes no `target_feature = "atomics"` to `cfg`, so the WASI
// target stands for the threads build: the engine is built for WASI only as
// `wasm32-wasip1-threads`.
#[cfg(target_os = "wasi")]
#[path = "wasm_threads.rs"]
mod threads;

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
pub(crate) const REQUEST_MAGIC: &[u8; 4] = b"ESCW";
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
pub(crate) const REQUEST_VERSION: u32 = 3;
/// Renders one page as a one-page render manifest does, preview or final.
pub(crate) const OP_RENDER_PAGE: u32 = 1;
/// Runs one page analysis a document plan asked for, and returns what the
/// next plan reads from it.
pub(crate) const OP_ANALYZE_PAGE: u32 = 2;
/// Plans an analyze manifest's document sequence from the analyses so far:
/// the next jobs, or every page's finished metadata.
pub(crate) const OP_PLAN_ANALYSIS: u32 = 3;
/// Samples one producer MRC page for document-wide ink calibration.
pub(crate) const OP_SAMPLE_INK: u32 = 4;
/// Reduces per-page ink samples into a document-level ink prior.
pub(crate) const OP_REDUCE_INK_PRIOR: u32 = 5;
/// Runs `PageLayoutNet` on an OCR page raster and returns semantic role grids,
/// column gutters, and table/figure boxes for Option B post-OCR structuring.
pub(crate) const OP_ANALYZE_OCR_LAYOUT: u32 = 6;
/// Runs `TableGridNet` on a cropped table region of an OCR page raster and
/// returns a validated split-and-merge cell grid with rowSpan/colSpan.
pub(crate) const OP_ANALYZE_TABLE_GRID: u32 = 7;
/// Runs `OrientationNet` on an OCR page raster and returns 4-way page rotation
/// probabilities (`0 / 90 / 180 / 270` deg CW) plus a readable-text confidence.
pub(crate) const OP_DETECT_ORIENTATION: u32 = 8;
/// Maximum page ink samples admitted in one reduce-ink-prior request.
pub(crate) const MAX_INK_PRIOR_SAMPLES: usize = 1_000_000;
/// Planes come back as pixels.
pub(crate) const PLANES_RAW: u32 = 0;
/// Planes come back as the file bytes the CLI writes to their destination.
pub(crate) const PLANES_ENCODED: u32 = 1;
pub(crate) const ATTACHMENT_INPUT: u32 = 1;
pub(crate) const ATTACHMENT_ANALYSIS: u32 = 2;
pub(crate) const ATTACHMENT_TRUSTED_FOREGROUND_SELECTION: u32 = 3;
pub(crate) const ATTACHMENT_TRUSTED_MRC_BACKGROUND: u32 = 4;
pub(crate) const ATTACHMENT_DETAIL_BASE_METADATA: u32 = 5;
pub(crate) const ATTACHMENT_DETAIL_BASE_SOURCE: u32 = 6;
pub(crate) const ATTACHMENT_DETAIL_BASE_CLEANED: u32 = 7;
const ATTACHMENT_ROLES: usize = 7;
pub(crate) const PLANE_ROLE_COMPOSITE: u32 = 1;
pub(crate) const PLANE_ROLE_BILEVEL: u32 = 2;
pub(crate) const PLANE_ROLE_BACKGROUND: u32 = 3;
pub(crate) const PLANE_ROLE_FOREGROUND_MASK: u32 = 4;
pub(crate) const PLANE_ROLE_FOREGROUND_ALPHA: u32 = 5;
pub(crate) const PLANE_ROLE_PICTURE_MASK: u32 = 6;
pub(crate) const PLANE_ROLE_TONE_PRESERVATION_ALPHA: u32 = 7;
pub(crate) const PLANE_KIND_GRAY8: u32 = 1;
pub(crate) const PLANE_KIND_RGB8: u32 = 2;
/// Packed rows, most significant bit first, one is black: a PBM P4 payload.
pub(crate) const PLANE_KIND_BILEVEL1: u32 = 3;
pub(crate) const PLANE_ENCODING_RAW: u32 = 0;
pub(crate) const PLANE_ENCODING_PNG: u32 = 1;
pub(crate) const PLANE_ENCODING_PBM: u32 = 2;
pub(crate) const PLANE_ENCODING_PPM: u32 = 3;
pub(crate) const PLANE_ENCODING_PGM: u32 = 4;
pub(crate) const U32_BYTES: usize = std::mem::size_of::<u32>();
/// magic, version, operation, plane encoding, request JSON length and
/// attachment count; then each attachment's role and length, the JSON, and the
/// attachments' bytes in table order.
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
pub(crate) const REQUEST_HEADER_BYTES: usize = REQUEST_MAGIC.len() + 5 * U32_BYTES;
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
pub(crate) const ATTACHMENT_HEADER_BYTES: usize = 2 * U32_BYTES;
/// Result: page metadata JSON length, details JSON length and output count,
/// then the two JSONs, then each output.
pub(crate) const RESULT_HEADER_BYTES: usize = 3 * U32_BYTES;
/// Output: metadata JSON length and plane count, then the JSON and its planes.
pub(crate) const OUTPUT_HEADER_BYTES: usize = 2 * U32_BYTES;
/// Plane: role, kind, encoding, width, height, byte length; then the bytes.
pub(crate) const PLANE_HEADER_BYTES: usize = 6 * U32_BYTES;
/// A request's JSON is one manifest's worth of pages at most, as the CLI reads.
pub(crate) const MAX_REQUEST_JSON_BYTES: usize = MAX_MANIFEST_BYTES;
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
pub(crate) const MAX_REQUEST_BYTES: usize = WASM_MAX_BUFFER_BYTES;
pub(crate) const MAX_OUTPUT_BYTES: usize = WASM_MAX_BUFFER_BYTES;

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
thread_local! {
    static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(MAX_REQUEST_BYTES) };
    static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Conservative cap for the persistent single-page preview cache retained on
/// warm WASM workers, kept well inside the 256 MiB warm-worker ceiling.
const PREVIEW_PERSISTENT_CACHE_BYTES: usize = 64 * 1024 * 1024;

struct PreviewCacheSlot {
    cached: Option<PageCache>,
}

impl PreviewCacheSlot {
    const fn new() -> Self {
        Self { cached: None }
    }

    fn acquire(&mut self, fingerprint: SourceFingerprint) -> PageCache {
        if let Some(existing) = &self.cached {
            if !existing.shared.is_poisoned() {
                if existing.source == fingerprint {
                    return existing.clone();
                }
                existing.clear();
                let next = PageCache::new(Arc::clone(&existing.shared), fingerprint);
                self.cached = Some(next.clone());
                return next;
            }
        }
        let next = PageCache::new(
            Arc::new(Mutex::new(ByteLru::new(PREVIEW_PERSISTENT_CACHE_BYTES))),
            fingerprint,
        );
        self.cached = Some(next.clone());
        next
    }

    fn clear(&mut self) {
        if let Some(existing) = self.cached.take() {
            existing.clear();
        }
    }
}

#[cfg(not(target_os = "wasi"))]
thread_local! {
    static PREVIEW_CACHE: RefCell<PreviewCacheSlot> = const { RefCell::new(PreviewCacheSlot::new()) };
}

#[cfg(not(target_os = "wasi"))]
fn with_preview_cache<R>(f: impl FnOnce(&mut PreviewCacheSlot) -> R) -> R {
    PREVIEW_CACHE.with(|slot| f(&mut slot.borrow_mut()))
}

// On `wasm32-wasip1-threads`, each request executes on whichever Rayon pool
// worker picks up the spawned job, so the single-page preview cache must live
// at module scope rather than thread-locally to hit across requests and clear
// deterministically for the entire worker instance.
#[cfg(target_os = "wasi")]
static PREVIEW_CACHE: OnceLock<Mutex<PreviewCacheSlot>> = OnceLock::new();

#[cfg(target_os = "wasi")]
fn with_preview_cache<R>(f: impl FnOnce(&mut PreviewCacheSlot) -> R) -> R {
    let mutex = PREVIEW_CACHE.get_or_init(|| Mutex::new(PreviewCacheSlot::new()));
    let mut guard = mutex.lock().unwrap_or_else(|poisoned| {
        let mut inner = poisoned.into_inner();
        inner.clear();
        inner
    });
    f(&mut guard)
}

fn clear_preview_cache() {
    with_preview_cache(PreviewCacheSlot::clear);
}

fn preview_page_cache(fingerprint: SourceFingerprint) -> PageCache {
    with_preview_cache(|slot| slot.acquire(fingerprint))
}

fn preview_source_fingerprint(
    request: &WasmRenderPageRequestV2,
    frame: &RequestFrame<'_>,
) -> SourceFingerprint {
    let mut hasher = Sha256::new();
    hasher.update(&[
        u8::from(request.analysis_is_input),
        u8::from(request.trusted_foreground_jbig2),
        u8::from(request.analysis_dpi.is_some()),
    ]);
    hasher.update(
        &request
            .analysis_dpi
            .map(f64::to_bits)
            .unwrap_or(0)
            .to_le_bytes(),
    );
    let mut total_bytes = 0u64;
    for role in 1..=(ATTACHMENT_ROLES as u32) {
        if let Some(bytes) = frame.attachment(role) {
            hasher.update(&role.to_le_bytes());
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        }
    }
    SourceFingerprint::from_content_digest(
        request.source_page_index,
        hasher.finalize(),
        total_bytes,
    )
}

static NEVER_CANCELED: AtomicBool = AtomicBool::new(false);

/// A render request: one page of a render manifest. Its input raster is the
/// `input` attachment; the separate analysis plane, the producer MRC layers
/// and a detail render's base are their own attachments.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmRenderPageRequestV2 {
    pub(crate) options: CleanupOptions,
    pub(crate) source_page_index: usize,
    pub(crate) canvas_scope: CanvasScope,
    pub(crate) render_mode: RenderMode,
    /// The resolution of the fixed analysis plane: the `analysis` attachment,
    /// or the input itself when `analysisIsInput` is set.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) analysis_dpi: Option<f64>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) analysis_is_input: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) document_prior: Option<DocumentPrior>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) document_canvas: Option<DocumentCanvas>,
    /// The trusted foreground selection is a PDF JBIG2 generic region, which
    /// the CLI recognizes by its `.jb2e` file type, rather than a raster.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) trusted_foreground_jbig2: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) detail_render_plan: Option<DetailRenderGeometry>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) pdf_page: Option<PdfPageGeometry>,
    /// Each output destination's planes, as a manifest page's `outputs` list
    /// them. Absent, every output takes its composite only, as the direct
    /// CLI's destinations do.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) outputs: Option<Vec<OutputPlanes>>,
    /// Optional document-wide ink prior and source sample for stabilizing a
    /// thin producer-authored bilevel foreground. Absent keeps uncalibrated
    /// rendering behavior.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) ink_consistency: Option<WasmRenderInkConsistencyV3>,
    /// When true on a single-output render, runs `OrientationNet` on the
    /// published composite plane and returns `{"orientation": ...}` in
    /// `detailsJson`. Orientation errors are isolated so preprocessing still
    /// succeeds with `orientation: null`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) detect_orientation: bool,
    /// When true on a single-output render, runs `PageLayoutNet` on the
    /// published composite plane in-memory (unless `detectOrientation` was also
    /// requested and predicted a high-confidence non-zero rotation) and returns
    /// `{"layoutAnalysis": ...}` in `detailsJson`. Layout errors are isolated
    /// so preprocessing still succeeds with `layoutAnalysis: null`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) analyze_layout: bool,
}

/// Optional details returned by `OP_RENDER_PAGE` when `detectOrientation` or
/// `analyzeLayout` is requested.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WasmRenderPageDetailsV3 {
    #[serde(skip_serializing_if = "Option::is_none")]
    orientation: Option<Option<evb_ml::orientation::OrientationPrediction>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout_analysis: Option<Option<evb_ml::page_layout::PageLayoutAnalysis>>,
}

/// Per-page document ink consistency evidence passed to a render request.
#[derive(Clone, Copy, Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmRenderInkConsistencyV3 {
    pub(crate) document_ink_prior: ResolvedDocumentInkPrior,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) source_sample: Option<DocumentInkSample>,
}

/// Samples one producer MRC page for document-wide ink calibration.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmSampleInkRequestV3 {
    pub(crate) source_page_index: usize,
    pub(crate) output_mode: OutputMode,
    pub(crate) source_has_bilevel_layer: bool,
    pub(crate) thickness: i8,
    pub(crate) max_pixels: u64,
    #[serde(rename = "maxDimensionPx")]
    pub(crate) max_dimension: u32,
    /// The trusted foreground selection is a PDF JBIG2 generic region, which
    /// the CLI recognizes by its `.jb2e` file type, rather than a raster.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) trusted_foreground_jbig2: bool,
}

/// The ink sample returned for one producer MRC page, or null when ineligible,
/// incomplete, or carrying no body text.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct WasmSampleInkDetailsV3 {
    pub(crate) sample: Option<DocumentInkSample>,
}

fn deserialize_ink_samples<'de, D>(
    deserializer: D,
) -> Result<Vec<Option<DocumentInkSample>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec::<D, Option<DocumentInkSample>, MAX_INK_PRIOR_SAMPLES>(deserializer)
}

/// Reduces per-page ink samples into a document-level ink prior.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmReduceInkPriorRequestV3 {
    #[serde(deserialize_with = "deserialize_ink_samples")]
    pub(crate) samples: Vec<Option<DocumentInkSample>>,
}

/// The resolved document-level ink prior reduced from page samples.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct WasmReduceInkPriorDetailsV3 {
    pub(crate) document_ink_prior: ResolvedDocumentInkPrior,
}

/// Requests `PageLayoutNet` semantic layout analysis on one OCR page raster.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmAnalyzeOcrLayoutRequestV3 {
    #[serde(default)]
    pub(crate) source_page_index: usize,
}

/// Maximum word boxes admitted in one table-grid analysis request.
pub(crate) const MAX_TABLE_GRID_WORDS: usize = 16_384;

fn deserialize_table_words<'de, D>(
    deserializer: D,
) -> Result<Vec<evb_ml::table_grid::TableWordBox>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec::<D, evb_ml::table_grid::TableWordBox, MAX_TABLE_GRID_WORDS>(
        deserializer,
    )
}

/// Requests `TableGridNet` split-and-merge analysis on one normalized table region.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmAnalyzeTableGridRequestV3 {
    #[serde(default)]
    pub(crate) source_page_index: usize,
    /// Normalized `[x1, y1, x2, y2]` table region inside the page raster (`[0, 1]`).
    pub(crate) table_bbox: [f32; 4],
    #[serde(default, deserialize_with = "deserialize_table_words")]
    pub(crate) words: Vec<evb_ml::table_grid::TableWordBox>,
}

/// Requests `OrientationNet` 4-way page orientation detection on one OCR page raster.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmDetectOrientationRequestV3 {
    #[serde(default)]
    pub(crate) source_page_index: usize,
}

/// An analyze request: one page of an analyze manifest's first pass, or its
/// rerun under the document prior reconciliation chose.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmAnalyzePageRequestV2 {
    pub(crate) options: CleanupOptions,
    pub(crate) source_page_index: usize,
    pub(crate) canvas_scope: CanvasScope,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) analysis_purpose: AnalysisPurpose,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) document_prior: Option<DocumentPrior>,
}

/// What an analysis returns beside its page metadata.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct WasmAnalyzePageDetailsV2 {
    pub(crate) reconciliation: ReconciliationCandidate,
}

/// One page of a document analysis.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmAnalysisPageV3 {
    /// The options its primary analysis runs with.
    pub(crate) options: CleanupOptions,
    pub(crate) source_page_index: usize,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) document_prior: Option<DocumentPrior>,
    /// Where the finished analysis is placed on the PDF page.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) pdf_page: Option<PdfPageGeometry>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) alternate_view: Option<AlternateView>,
}

/// One analysis a plan asked for, as the analyze operation returned it: its
/// page metadata JSON verbatim, so every value round-trips exactly, or none
/// where the host could not supply an alternate raster.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmPageAnalysisV3 {
    pub(crate) job: AnalysisJob,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) page_metadata_json: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) reconciliation: Option<ReconciliationCandidate>,
}

/// One analyze manifest's pages and the analyses its plan has asked for.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WasmPlanAnalysisRequestV3 {
    pub(crate) render_mode: RenderMode,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) document_canvas: Option<DocumentCanvas>,
    pub(crate) pages: Vec<WasmAnalysisPageV3>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub(crate) analyses: Vec<WasmPageAnalysisV3>,
}

/// The analyses to run next, or every page's finished metadata JSON, exactly
/// as an analyze manifest writes its page files.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum WasmPlanAnalysisResultV3 {
    Analyze { jobs: Vec<AnalysisJob> },
    Finished { pages: Vec<String> },
}

/// An operation on Scan Cleanup's typed request boundary.
#[derive(Clone, Copy)]
#[repr(u32)]
pub enum RequestOperation {
    RenderPage = OP_RENDER_PAGE,
    AnalyzePage = OP_ANALYZE_PAGE,
    PlanAnalysis = OP_PLAN_ANALYSIS,
    SampleInk = OP_SAMPLE_INK,
    ReduceInkPrior = OP_REDUCE_INK_PRIOR,
    AnalyzeOcrLayout = OP_ANALYZE_OCR_LAYOUT,
    AnalyzeTableGrid = OP_ANALYZE_TABLE_GRID,
    DetectOrientation = OP_DETECT_ORIENTATION,
}

#[derive(Clone, Copy)]
#[repr(u32)]
pub enum PlaneEncoding {
    Raw = PLANES_RAW,
    Encoded = PLANES_ENCODED,
}

#[derive(Clone, Copy)]
#[repr(u32)]
pub enum Attachment {
    Input = ATTACHMENT_INPUT,
    Analysis = ATTACHMENT_ANALYSIS,
    TrustedForeground = ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
    TrustedBackground = ATTACHMENT_TRUSTED_MRC_BACKGROUND,
    DetailBaseMetadata = ATTACHMENT_DETAIL_BASE_METADATA,
    DetailBaseSource = ATTACHMENT_DETAIL_BASE_SOURCE,
    DetailBaseCleaned = ATTACHMENT_DETAIL_BASE_CLEANED,
}

/// The operation's wire metadata and its role-tagged positional attachments.
pub struct Request<'a> {
    pub operation: RequestOperation,
    pub plane_encoding: PlaneEncoding,
    pub metadata: &'a [u8],
    pub attachments: &'a [(Attachment, &'a [u8])],
}

/// Runs the same engine operation as the WASM wrapper, without the ABI frame.
pub fn execute_request(request: Request<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut attachments = [None; ATTACHMENT_ROLES];
    for &(role, bytes) in request.attachments {
        let slot = &mut attachments[role as usize - 1];
        if slot.is_some() || bytes.is_empty() {
            return Err(invalid(
                "Scan-cleanup request repeats an attachment or carries an empty one",
            )
            .into());
        }
        *slot = Some(bytes);
    }
    execute_frame(&RequestFrame {
        operation: request.operation as u32,
        plane_encoding: request.plane_encoding as u32,
        request_json: request.metadata,
        attachments,
    })
}

struct RequestFrame<'a> {
    operation: u32,
    plane_encoding: u32,
    request_json: &'a [u8],
    attachments: [Option<&'a [u8]>; ATTACHMENT_ROLES],
}

impl<'a> RequestFrame<'a> {
    fn attachment(&self, role: u32) -> Option<&'a [u8]> {
        self.attachments[role as usize - 1]
    }

    /// Admits only the attachments and plane encoding an operation reads.
    fn admit(&self, roles: &[u32], plane_encodings: &[u32]) -> Result<(), NativeError> {
        if !plane_encodings.contains(&self.plane_encoding) {
            return Err(invalid(format!(
                "Unsupported scan-cleanup WASM plane encoding: {}",
                self.plane_encoding
            )));
        }
        for (index, attachment) in self.attachments.iter().enumerate() {
            let role = index as u32 + 1;
            if attachment.is_some() && !roles.contains(&role) {
                return Err(invalid(format!(
                    "Scan-cleanup WASM operation {} takes no attachment of role {role}",
                    self.operation
                )));
            }
        }
        Ok(())
    }

    fn required(&self, role: u32, label: &str) -> Result<&'a [u8], NativeError> {
        self.attachment(role)
            .ok_or_else(|| invalid(format!("Scan-cleanup WASM request has no {label}")))
    }
}

enum AnalysisRaster<'a> {
    None,
    Input,
    Separate(&'a [u8]),
}

/// One page's rasters as request attachments.
struct RequestRasters<'a> {
    input: &'a [u8],
    analysis: AnalysisRaster<'a>,
    trusted_foreground_selection: Option<&'a [u8]>,
    trusted_foreground_jbig2: bool,
    trusted_mrc_background: Option<&'a [u8]>,
    detail_base_metadata: Option<&'a [u8]>,
    detail_base_source: Option<&'a [u8]>,
    detail_base_cleaned: Option<&'a [u8]>,
    source_page_index: usize,
}

fn decode_raster<T>(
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
        .ok_or_else(|| {
            invalid(format!(
                "The browser cleanup request has no {raster:?} raster"
            ))
        })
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

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub extern "C" fn evb_scan_cleanup_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

/// # Safety
/// `pointer` and `byte_length` must be the values `evb_scan_cleanup_alloc`
/// returned and was called with; any other pair is ignored.
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub unsafe extern "C" fn evb_scan_cleanup_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
}

/// Runs one request frame. Returns 0 with the result frame at
/// `evb_scan_cleanup_output_ptr`, or -1 with a native error envelope at
/// `evb_scan_cleanup_error_ptr`.
///
/// The threads build also returns -2 when one of its host threads has trapped
/// (see `evb_scan_cleanup_thread_fault_ptr`), before, during or right after
/// the request. It then writes no result and builds no error envelope, and it
/// frees nothing, leaking what it holds: a dead thread may hold the
/// allocator's lock or one of the engine's own, and a free or an allocation
/// could wait on it forever. The instance is unusable. The host must drop it,
/// its memory and its threads without calling into it again, not even
/// `evb_scan_cleanup_free`.
///
/// # Safety
/// `request_pointer` must be the live allocation of `request_len` bytes.
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub unsafe extern "C" fn evb_scan_cleanup_run(
    request_pointer: *const u8,
    request_len: usize,
) -> i32 {
    #[cfg(target_os = "wasi")]
    if threads::faulted() {
        return threads::ENGINE_FAULT;
    }
    clear_last_result();
    if request_pointer.is_null() || request_len == 0 || request_len > MAX_REQUEST_BYTES {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "Scan-cleanup WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "Scan-cleanup WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    let request = slice::from_raw_parts(request_pointer, request_len);
    #[cfg(all(
        target_family = "wasm",
        target_os = "unknown",
        feature = "wasm-exports"
    ))]
    crate::sub_page_progress::reset_sub_page_progress();
    #[cfg(not(target_os = "wasi"))]
    let outcome = execute(request);
    #[cfg(target_os = "wasi")]
    let Some(outcome) = threads::execute_on_pool(request) else {
        return threads::ENGINE_FAULT;
    };
    match outcome {
        Ok(output) => {
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
            0
        }
        Err(envelope) => {
            set_error_envelope(envelope);
            -1
        }
    }
}

/// One request's result frame, or the error envelope the host reads instead.
#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn execute(request: &[u8]) -> Result<Vec<u8>, NativeErrorEnvelope> {
    match std::panic::catch_unwind(|| run_request(request)) {
        Ok(Ok(output)) if output.len() <= MAX_OUTPUT_BYTES => Ok(output),
        Ok(Ok(_)) => Err(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "Scan-cleanup WASM output exceeds the admission ceiling".to_string(),
        }),
        Ok(Err(error)) => Err(NativeErrorEnvelope::from_error(error.as_ref())),
        Err(_) => Err(NativeErrorEnvelope {
            code: NativeErrorCode::Panic,
            message: "Native scan cleanup panicked".to_string(),
        }),
    }
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub extern "C" fn evb_scan_cleanup_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub extern "C" fn evb_scan_cleanup_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub extern "C" fn evb_scan_cleanup_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
#[cfg_attr(target_family = "wasm", no_mangle)]
pub extern "C" fn evb_scan_cleanup_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn set_error_envelope(envelope: NativeErrorEnvelope) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = envelope.to_json().into_bytes());
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn clear_last_result() {
    // Release the previous result's capacity: a page's planes can be large.
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| slot.borrow_mut().clear());
}

fn invalid(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message)
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
pub(crate) fn run_request(request: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    execute_frame(&parse_request_frame(request)?)
}

fn execute_frame(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    if frame.request_json.len() > MAX_REQUEST_JSON_BYTES {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            "Scan-cleanup request JSON exceeds the admission ceiling",
        )
        .into());
    }
    if frame.operation != OP_RENDER_PAGE {
        clear_preview_cache();
    }
    match frame.operation {
        OP_RENDER_PAGE => run_render_page(frame),
        OP_ANALYZE_PAGE => run_analyze_page(frame),
        OP_PLAN_ANALYSIS => run_plan_analysis(frame),
        OP_SAMPLE_INK => run_sample_ink(frame),
        OP_REDUCE_INK_PRIOR => run_reduce_ink_prior(frame),
        OP_ANALYZE_OCR_LAYOUT => run_analyze_ocr_layout(frame),
        OP_ANALYZE_TABLE_GRID => run_analyze_table_grid(frame),
        OP_DETECT_ORIENTATION => run_detect_orientation(frame),
        operation => Err(invalid(format!(
            "Unsupported scan-cleanup WASM operation: {operation}"
        ))
        .into()),
    }
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn parse_request_frame(request: &[u8]) -> Result<RequestFrame<'_>, NativeError> {
    if request.len() < REQUEST_HEADER_BYTES {
        return Err(invalid("Truncated scan-cleanup WASM request"));
    }
    let mut offset = 0usize;
    if take(request, &mut offset, REQUEST_MAGIC.len())? != REQUEST_MAGIC {
        return Err(invalid("Invalid scan-cleanup WASM request magic"));
    }
    let version = read_u32(request, &mut offset)?;
    if version != REQUEST_VERSION {
        return Err(invalid(format!(
            "Unsupported scan-cleanup WASM request version: {version}"
        )));
    }
    let operation = read_u32(request, &mut offset)?;
    let plane_encoding = read_u32(request, &mut offset)?;
    let request_json_len = read_len(request, &mut offset)?;
    let attachment_count = read_len(request, &mut offset)?;
    if request_json_len > MAX_REQUEST_JSON_BYTES {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            format!(
                "Scan-cleanup WASM request JSON exceeds the {MAX_REQUEST_JSON_BYTES}-byte admission ceiling"
            ),
        ));
    }
    if attachment_count > ATTACHMENT_ROLES {
        return Err(invalid(
            "Scan-cleanup WASM request has too many attachments",
        ));
    }
    if request.len() < REQUEST_HEADER_BYTES + attachment_count * ATTACHMENT_HEADER_BYTES {
        return Err(invalid("Truncated scan-cleanup WASM request"));
    }
    let mut table = Vec::with_capacity(attachment_count);
    for _ in 0..attachment_count {
        let role = read_u32(request, &mut offset)?;
        let len = read_len(request, &mut offset)?;
        if role == 0 || role as usize > ATTACHMENT_ROLES {
            return Err(invalid(format!(
                "Unknown scan-cleanup WASM attachment role: {role}"
            )));
        }
        if len == 0 {
            return Err(invalid(format!(
                "Scan-cleanup WASM attachment of role {role} is empty"
            )));
        }
        table.push((role, len));
    }
    let request_json = take(request, &mut offset, request_json_len)?;
    let mut attachments = [None; ATTACHMENT_ROLES];
    for (role, len) in table {
        let slot = &mut attachments[role as usize - 1];
        if slot.is_some() {
            return Err(invalid(format!(
                "Scan-cleanup WASM request repeats attachment role {role}"
            )));
        }
        *slot = Some(take(request, &mut offset, len)?);
    }
    if offset != request.len() {
        return Err(invalid("Trailing bytes in scan-cleanup WASM request"));
    }
    Ok(RequestFrame {
        operation,
        plane_encoding,
        request_json,
        attachments,
    })
}

fn page_cache(source_page_index: usize) -> PageCache {
    // One request is one page, so its cache only ever holds that page's
    // stages; the render budget bounds it as it bounds a render manifest's.
    PageCache::new(
        request_cache(),
        SourceFingerprint::in_memory(source_page_index),
    )
}

/// Collects published planes into the result frame, as pixels or as the bytes
/// the CLI writes to each plane's destination.
struct FramePlaneSink {
    encoded: bool,
    planes: Vec<FramePlane>,
    detect_orientation: bool,
    orientation: Option<evb_ml::orientation::OrientationPrediction>,
    analyze_layout: bool,
    layout_analysis: Option<evb_ml::page_layout::PageLayoutAnalysis>,
}

struct FramePlane {
    role: u32,
    kind: u32,
    encoding: u32,
    width: usize,
    height: usize,
    data: Vec<u8>,
}

fn plane_role_code(role: PlaneRole) -> u32 {
    match role {
        PlaneRole::Composite => PLANE_ROLE_COMPOSITE,
        PlaneRole::Bilevel => PLANE_ROLE_BILEVEL,
        PlaneRole::Background => PLANE_ROLE_BACKGROUND,
        PlaneRole::ForegroundMask => PLANE_ROLE_FOREGROUND_MASK,
        PlaneRole::ForegroundAlpha => PLANE_ROLE_FOREGROUND_ALPHA,
        PlaneRole::PictureMask => PLANE_ROLE_PICTURE_MASK,
        PlaneRole::TonePreservationAlpha => PLANE_ROLE_TONE_PRESERVATION_ALPHA,
    }
}

/// Packs a bilevel image into raw PBM P4 row bytes (MSB-first, one is black)
/// without allocating a P4 header or copying the payload a second time.
fn pack_raw_bilevel(image: &BinaryImage) -> Result<Vec<u8>, String> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Err("PBM P4 dimensions must be positive".to_string());
    }
    let row_stride = width
        .checked_add(7)
        .ok_or_else(|| "PBM P4 row stride overflow".to_string())?
        / 8;
    let bitmap_len = row_stride
        .checked_mul(height)
        .ok_or_else(|| "PBM P4 payload size overflow".to_string())?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(bitmap_len)
        .map_err(|_| "Raw bilevel plane exceeds available memory".to_string())?;
    let words_per_line = image.words_per_line();
    let full_words = row_stride / 4;
    let tail_bytes = row_stride % 4;
    let tail_bits = width % 8;
    let tail_mask = if tail_bits != 0 {
        u8::MAX << (8 - tail_bits)
    } else {
        u8::MAX
    };
    for row in image.words().chunks_exact(words_per_line) {
        for word in &row[..full_words] {
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        if tail_bytes != 0 {
            let word_bytes = row[full_words].to_be_bytes();
            bytes.extend_from_slice(&word_bytes[..tail_bytes]);
        }
        if tail_bits != 0 {
            let last = bytes.len() - 1;
            bytes[last] &= tail_mask;
        }
    }
    Ok(bytes)
}

fn detect_orientation_from_plane(
    pixels: &PlanePixels<'_>,
) -> Option<evb_ml::orientation::OrientationPrediction> {
    let (width, height) = match pixels {
        PlanePixels::Gray(image) => (image.width(), image.height()),
        PlanePixels::Rgb(image) => (image.width(), image.height()),
        PlanePixels::Bilevel(image) => (image.width(), image.height()),
    };
    if width == 0 || height == 0 {
        return None;
    }
    let prediction = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match pixels {
        PlanePixels::Gray(image) => {
            evb_ml::orientation::detect_page_orientation_gray(width, height, |x, y| image.get(x, y))
        }
        PlanePixels::Rgb(image) => {
            evb_ml::orientation::detect_page_orientation(width, height, |x, y| image.get(x, y))
        }
        PlanePixels::Bilevel(image) => {
            evb_ml::orientation::detect_page_orientation_gray(width, height, |x, y| {
                if image.get(x, y) {
                    0
                } else {
                    255
                }
            })
        }
    }))
    .ok()?;
    let valid = matches!(prediction.detected_degrees, 0 | 90 | 180 | 270)
        && prediction.confidence.is_finite()
        && (0.0..=1.0).contains(&prediction.confidence)
        && prediction.has_text.is_finite()
        && (0.0..=1.0).contains(&prediction.has_text)
        && prediction
            .probabilities
            .iter()
            .all(|prob| prob.is_finite() && (0.0..=1.0).contains(prob));
    valid.then_some(prediction)
}

fn analyze_layout_from_plane(
    pixels: &PlanePixels<'_>,
) -> Option<evb_ml::page_layout::PageLayoutAnalysis> {
    let (width, height) = match pixels {
        PlanePixels::Gray(image) => (image.width(), image.height()),
        PlanePixels::Rgb(image) => (image.width(), image.height()),
        PlanePixels::Bilevel(image) => (image.width(), image.height()),
    };
    if width == 0 || height == 0 {
        return None;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match pixels {
        PlanePixels::Gray(image) => {
            evb_ml::page_layout::analyze_page_layout_gray(width, height, |x, y| image.get(x, y))
        }
        PlanePixels::Rgb(image) => {
            evb_ml::page_layout::analyze_page_layout(width, height, |x, y| image.get(x, y))
        }
        PlanePixels::Bilevel(image) => {
            evb_ml::page_layout::analyze_page_layout_gray(width, height, |x, y| {
                if image.get(x, y) {
                    0
                } else {
                    255
                }
            })
        }
    }))
    .ok()
}

impl PlaneSink for FramePlaneSink {
    fn publish(&mut self, plane: &OutputPlane<'_>) -> Result<(), String> {
        let (kind, width, height) = match &plane.pixels {
            PlanePixels::Gray(image) => (PLANE_KIND_GRAY8, image.width(), image.height()),
            PlanePixels::Rgb(image) => (PLANE_KIND_RGB8, image.width(), image.height()),
            PlanePixels::Bilevel(image) => (PLANE_KIND_BILEVEL1, image.width(), image.height()),
        };
        let (encoding, data) = if self.encoded {
            let encoding = match plane.file {
                PlaneFile::Png => PLANE_ENCODING_PNG,
                PlaneFile::Pbm => PLANE_ENCODING_PBM,
                PlaneFile::Ppm => PLANE_ENCODING_PPM,
                PlaneFile::Pgm => PLANE_ENCODING_PGM,
            };
            (encoding, plane.encode()?)
        } else {
            let data = match &plane.pixels {
                PlanePixels::Gray(image) => {
                    let byte_len = image.width().checked_mul(image.height()).ok_or_else(|| {
                        "Raw grayscale plane exceeds the address space".to_string()
                    })?;
                    let mut data = Vec::new();
                    data.try_reserve_exact(byte_len)
                        .map_err(|_| "Raw grayscale plane exceeds available memory".to_string())?;
                    if image.stride() == image.width() {
                        data.extend_from_slice(&image.data()[..byte_len]);
                    } else {
                        for y in 0..image.height() {
                            data.extend_from_slice(image.row(y));
                        }
                    }
                    data
                }
                PlanePixels::Rgb(image) => {
                    let mut data = Vec::new();
                    data.try_reserve_exact(image.data().len())
                        .map_err(|_| "Raw RGB plane exceeds available memory".to_string())?;
                    data.extend_from_slice(image.data());
                    data
                }
                PlanePixels::Bilevel(image) => pack_raw_bilevel(image)?,
            };
            (PLANE_ENCODING_RAW, data)
        };
        self.planes.push(FramePlane {
            role: plane_role_code(plane.role),
            kind,
            encoding,
            width,
            height,
            data,
        });
        if self.detect_orientation && plane.role == PlaneRole::Composite {
            self.orientation = detect_orientation_from_plane(&plane.pixels);
        }
        if self.analyze_layout && plane.role == PlaneRole::Composite {
            let will_rotate = self.orientation.is_some_and(|prediction| {
                prediction.detected_degrees != 0
                    && prediction.confidence
                        >= evb_ml::orientation::ORIENTATION_CONFIDENCE_THRESHOLD
                    && prediction.has_text >= evb_ml::orientation::ORIENTATION_HAS_TEXT_THRESHOLD
            });
            if !self.detect_orientation || (self.orientation.is_some() && !will_rotate) {
                self.layout_analysis = analyze_layout_from_plane(&plane.pixels);
            }
        }
        Ok(())
    }

    fn discard(&mut self, role: PlaneRole) {
        if role == PlaneRole::Composite {
            self.orientation = None;
            self.layout_analysis = None;
        }
        let role = plane_role_code(role);
        self.planes.retain(|plane| plane.role != role);
    }
}

struct FrameOutput {
    metadata_json: Vec<u8>,
    planes: Vec<FramePlane>,
}

fn run_render_page(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(
        &[
            ATTACHMENT_INPUT,
            ATTACHMENT_ANALYSIS,
            ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
            ATTACHMENT_TRUSTED_MRC_BACKGROUND,
            ATTACHMENT_DETAIL_BASE_METADATA,
            ATTACHMENT_DETAIL_BASE_SOURCE,
            ATTACHMENT_DETAIL_BASE_CLEANED,
        ],
        &[PLANES_RAW, PLANES_ENCODED],
    )?;
    let request: WasmRenderPageRequestV2 =
        deserialize_json_slice(frame.request_json, "scan-cleanup WASM render request")?;
    let final_render = request.render_mode == RenderMode::Final;
    // OCR preprocessing runs single-shot per page (and may skip stage caching
    // altogether via the L1 fast path), so bypass and clear the persistent
    // preview cache to avoid SHA-256 hashing every OCR raster or retaining 64 MiB.
    if final_render || request.options.ocr_mode {
        clear_preview_cache();
    }
    let input = frame.required(ATTACHMENT_INPUT, "input raster")?;
    let analysis = match (
        frame.attachment(ATTACHMENT_ANALYSIS),
        request.analysis_is_input,
    ) {
        (None, false) => AnalysisRaster::None,
        (None, true) => AnalysisRaster::Input,
        (Some(bytes), false) => AnalysisRaster::Separate(bytes),
        (Some(_), true) => {
            return Err(invalid(
                "A render request names the input as its analysis plane and also carries one",
            )
            .into())
        }
    };
    PageAdmission {
        operation: Operation::Render,
        render_mode: request.render_mode,
        source_page_index: request.source_page_index,
        options: &request.options,
        has_analysis_input: !matches!(analysis, AnalysisRaster::None),
        analysis_dpi: request.analysis_dpi,
        detail: request.detail_render_plan.as_ref(),
        document_prior: request.document_prior,
        output_destinations: request.outputs.as_ref().map_or(1, Vec::len),
    }
    .validate()?;
    validate_document_canvas(request.document_canvas)?;
    validate_matched_canvas_plan(
        Operation::Render,
        request.document_canvas,
        std::iter::once(&request.options),
    )?;
    let detail_attachments = [
        frame.attachment(ATTACHMENT_DETAIL_BASE_METADATA),
        frame.attachment(ATTACHMENT_DETAIL_BASE_SOURCE),
        frame.attachment(ATTACHMENT_DETAIL_BASE_CLEANED),
    ];
    if request.detail_render_plan.is_none() && detail_attachments.iter().any(Option::is_some) {
        return Err(invalid("Detail base attachments require a detailRenderPlan").into());
    }
    let rasters = RequestRasters {
        input,
        analysis,
        trusted_foreground_selection: frame.attachment(ATTACHMENT_TRUSTED_FOREGROUND_SELECTION),
        trusted_foreground_jbig2: request.trusted_foreground_jbig2,
        trusted_mrc_background: frame.attachment(ATTACHMENT_TRUSTED_MRC_BACKGROUND),
        detail_base_metadata: detail_attachments[0],
        detail_base_source: detail_attachments[1],
        detail_base_cleaned: detail_attachments[2],
        source_page_index: request.source_page_index,
    };
    let page_ink_consistency = match request.ink_consistency {
        Some(ink_consistency) => {
            ink_consistency.document_ink_prior.validate()?;
            if let Some(sample) = ink_consistency.source_sample {
                sample.validate().map_err(invalid)?;
            }
            let context = derive_page_ink_contexts_with_prior(
                &[ink_consistency.source_sample],
                ink_consistency.document_ink_prior.as_prior(),
            )[0];
            if let Some(context) = context {
                context.validate().map_err(invalid)?;
            }
            context
        }
        None => None,
    };
    let declared = request.outputs.as_deref().unwrap_or_default();
    let cache =
        if !final_render && request.detail_render_plan.is_none() && !request.options.ocr_mode {
            preview_page_cache(preview_source_fingerprint(&request, frame))
        } else {
            page_cache(request.source_page_index)
        };
    let rendered = render_page(
        &rasters,
        PageRenderRequest {
            options: &request.options,
            source_page_index: request.source_page_index,
            analysis_dpi: request.analysis_dpi,
            document_prior: request.document_prior,
            detail_render_plan: request.detail_render_plan.as_ref(),
            canvas_scope: request.canvas_scope,
            final_render,
            layer_destinations: OutputPlanes::take_layers(declared),
            page_ink_consistency,
        },
        &cache,
        &NEVER_CANCELED,
    )?;
    let output_count = rendered.outputs.len();
    let planes = match &request.outputs {
        Some(declared) if declared.len() < output_count => {
            return Err(invalid(format!(
            "Cleanup produced {output_count} pages but only {} output destinations were supplied",
            declared.len()
        ))
            .into())
        }
        Some(declared) => declared[..output_count].to_vec(),
        None => vec![OutputPlanes::default(); output_count],
    };
    let FinishedPage {
        outputs,
        mut metadata,
        options,
        ..
    } = finish_page(rendered, final_render, request.document_canvas, planes)?;
    let needs_canvas_placement = options.match_page_size && !options.ocr_mode;
    let mut frame_outputs = Vec::with_capacity(outputs.len());
    let mut geometries = if needs_canvas_placement {
        Vec::with_capacity(outputs.len())
    } else {
        Vec::new()
    };
    let mut matched_in_memory = if needs_canvas_placement {
        Vec::with_capacity(outputs.len())
    } else {
        Vec::new()
    };
    let total_outputs = u32::try_from(outputs.len()).unwrap_or(u32::MAX);
    let detect_fused_orientation = request.detect_orientation && outputs.len() == 1;
    let analyze_fused_layout = request.analyze_layout && outputs.len() == 1;
    let mut fused_orientation: Option<evb_ml::orientation::OrientationPrediction> = None;
    let mut fused_layout_analysis: Option<evb_ml::page_layout::PageLayoutAnalysis> = None;
    for (output_index, mut output) in outputs.into_iter().enumerate() {
        crate::sub_page_progress::report_sub_page_progress(
            crate::sub_page_progress::SubPageStage::Encode,
            u32::try_from(output_index).unwrap_or(u32::MAX),
            total_outputs,
        );
        let mut sink = FramePlaneSink {
            encoded: frame.plane_encoding == PLANES_ENCODED,
            planes: Vec::new(),
            detect_orientation: detect_fused_orientation,
            orientation: None,
            analyze_layout: analyze_fused_layout,
            layout_analysis: None,
        };
        output.publish(&mut sink)?;
        if detect_fused_orientation {
            fused_orientation = sink.orientation;
        }
        if analyze_fused_layout {
            fused_layout_analysis = sink.layout_analysis;
        }
        frame_outputs.push(FrameOutput {
            // The same compact serialization the CLI writes to its files.
            metadata_json: serde_json::to_vec(&output.result.metadata)?,
            planes: sink.planes,
        });
        if needs_canvas_placement {
            geometries.push(output.geometry(
                &options,
                request.source_page_index,
                request.document_canvas,
            ));
            matched_in_memory.push(output.matched_in_memory());
        }
        // Release each finished output's raster buffers before processing the
        // next output or framing the final response.
        drop(output);
        crate::sub_page_progress::report_sub_page_progress(
            crate::sub_page_progress::SubPageStage::Encode,
            u32::try_from(output_index + 1).unwrap_or(u32::MAX),
            total_outputs,
        );
    }
    // What a render manifest does once its pages are published, for this page.
    if let Some(pdf_page) = &request.pdf_page {
        plan_lossless_page(
            &mut metadata.outputs,
            pdf_page,
            metadata.rotation_degrees,
            &request.options,
            request.document_canvas,
            request.render_mode == RenderMode::Preview,
        );
    }
    if needs_canvas_placement {
        let matched = geometries
            .iter()
            .zip(&matched_in_memory)
            .map(|(geometry, &matched)| (geometry, matched))
            .collect::<Vec<_>>();
        for (index, placement, canvas) in
            plan_document_canvas_placements(&matched, request.document_canvas)?
        {
            frame_outputs[index].metadata_json = place_metadata_on_document_canvas(
                &frame_outputs[index].metadata_json,
                &geometries[index],
                placement,
                &canvas,
            )?;
        }
    }
    drop(geometries);
    drop(matched_in_memory);
    if let Some(pdf_page) = &request.pdf_page {
        for output in &mut frame_outputs {
            if let Some(metadata) =
                record_source_preservation_json(&output.metadata_json, pdf_page, &request.options)?
            {
                output.metadata_json = metadata;
            }
        }
    }
    let page_json = serde_json::to_vec(&metadata)?;
    drop(metadata);
    let details_json = if request.detect_orientation || request.analyze_layout {
        serde_json::to_vec(&WasmRenderPageDetailsV3 {
            orientation: request.detect_orientation.then_some(fused_orientation),
            layout_analysis: request.analyze_layout.then_some(fused_layout_analysis),
        })
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    encode_result(&page_json, &details_json, frame_outputs)
}

fn run_analyze_page(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(&[ATTACHMENT_INPUT], &[PLANES_RAW])?;
    let request: WasmAnalyzePageRequestV2 =
        deserialize_json_slice(frame.request_json, "scan-cleanup WASM analyze request")?;
    PageAdmission {
        operation: Operation::Analyze,
        render_mode: RenderMode::Preview,
        source_page_index: request.source_page_index,
        options: &request.options,
        has_analysis_input: false,
        analysis_dpi: None,
        detail: None,
        document_prior: request.document_prior,
        output_destinations: 0,
    }
    .validate()?;
    let rasters = RequestRasters {
        input: frame.required(ATTACHMENT_INPUT, "input raster")?,
        analysis: AnalysisRaster::None,
        trusted_foreground_selection: None,
        trusted_foreground_jbig2: false,
        trusted_mrc_background: None,
        detail_base_metadata: None,
        detail_base_source: None,
        detail_base_cleaned: None,
        source_page_index: request.source_page_index,
    };
    // The arguments an analyze manifest passes for each page, on its first
    // pass and on a rerun under the prior reconciliation chose.
    let (metadata, _) = classify_page(
        &rasters,
        &request.options,
        request.source_page_index,
        request.canvas_scope,
        request.document_prior,
        true,
        request.analysis_purpose == AnalysisPurpose::PagePlan,
        &page_cache(request.source_page_index),
        &NEVER_CANCELED,
    )?;
    let details = WasmAnalyzePageDetailsV2 {
        reconciliation: ReconciliationCandidate::of(&metadata),
    };
    encode_result(
        &serde_json::to_vec(&metadata)?,
        &serde_json::to_vec(&details)?,
        Vec::new(),
    )
}

fn run_plan_analysis(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(&[], &[PLANES_RAW])?;
    let request: WasmPlanAnalysisRequestV3 = deserialize_json_slice(
        frame.request_json,
        "scan-cleanup WASM analysis plan request",
    )?;
    if request.pages.len() > MAX_MANIFEST_PAGES_PER_BATCH {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            format!(
                "Scan-cleanup analysis exceeds the {MAX_MANIFEST_PAGES_PER_BATCH}-page batch limit"
            ),
        )
        .into());
    }
    validate_document_canvas(request.document_canvas)?;
    for page in &request.pages {
        validate_page_options(&page.options, page.source_page_index, false)?;
        if let Some(prior) = page.document_prior {
            prior.validate().map_err(invalid)?;
        }
        if let Some(view) = &page.alternate_view {
            view.validate().map_err(invalid)?;
        }
    }
    let mut analyses = Vec::with_capacity(request.analyses.len());
    for analysis in request.analyses {
        let metadata = match (analysis.page_metadata_json, analysis.reconciliation) {
            (Some(json), Some(candidate)) => {
                let mut metadata: PageResultMetadata =
                    deserialize_json_slice(json.as_bytes(), "scan-cleanup page analysis")?;
                candidate.restore(&mut metadata).map_err(invalid)?;
                Some(metadata)
            }
            (None, None) => None,
            _ => {
                return Err(invalid(
                    "A page analysis carries its metadata and reconciliation together",
                )
                .into())
            }
        };
        analyses.push(PageAnalysis {
            job: analysis.job,
            metadata,
        });
    }
    let document = AnalysisDocument {
        pages: request
            .pages
            .iter()
            .map(|page| AnalysisPage {
                document_prior: page.document_prior,
                alternate_view: page.alternate_view.as_ref(),
                placement: page
                    .pdf_page
                    .as_ref()
                    .map(|pdf_page| (pdf_page, &page.options)),
            })
            .collect(),
        document_canvas: request.document_canvas,
        preview: request.render_mode == RenderMode::Preview,
    };
    let result = match next_analysis_step(&document, &analyses)? {
        AnalysisStep::Analyze(jobs) => WasmPlanAnalysisResultV3::Analyze { jobs },
        AnalysisStep::Finished(pages) => WasmPlanAnalysisResultV3::Finished {
            pages: pages
                .iter()
                .map(serde_json::to_string)
                .collect::<Result<_, _>>()?,
        },
    };
    encode_result(&[], &serde_json::to_vec(&result)?, Vec::new())
}

fn run_sample_ink(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(
        &[
            ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
            ATTACHMENT_TRUSTED_MRC_BACKGROUND,
        ],
        &[PLANES_RAW],
    )?;
    let request: WasmSampleInkRequestV3 =
        deserialize_json_slice(frame.request_json, "scan-cleanup WASM ink sample request")?;
    let selection_bytes = frame.required(
        ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
        "trusted foreground selection",
    )?;
    let background_bytes =
        frame.required(ATTACHMENT_TRUSTED_MRC_BACKGROUND, "trusted MRC background")?;
    let page_number = request.source_page_index.saturating_add(1);
    if request.max_pixels == 0
        || request.max_pixels > crate::DEFAULT_MAX_PIXELS
        || request.max_dimension == 0
        || request.max_dimension > crate::DEFAULT_MAX_DIMENSION
    {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            format!(
                "Ink calibration page {page_number} raster guardrails exceed the native admission limits"
            ),
        )
        .into());
    }
    let sample = if ink_sample_eligible(
        request.output_mode,
        request.source_has_bilevel_layer,
        request.thickness,
    ) {
        let selection = decode_raster(
            request.source_page_index,
            format!("{:?}", PageRaster::TrustedForegroundMask),
            selection_bytes,
            |bytes| {
                raster::decode_foreground_selection_bytes(
                    bytes,
                    request.trusted_foreground_jbig2,
                    request.max_pixels,
                    request.max_dimension,
                )
            },
        )?;
        let (background_width, _) = decode_raster(
            request.source_page_index,
            format!("{:?}", PageRaster::TrustedMrcBackground),
            background_bytes,
            |bytes| {
                raster::decode_dimensions_bytes(bytes, request.max_pixels, request.max_dimension)
            },
        )?;
        ink_sample_of(&selection, background_width)
    } else {
        None
    };
    let details = WasmSampleInkDetailsV3 { sample };
    encode_result(&[], &serde_json::to_vec(&details)?, Vec::new())
}

fn run_reduce_ink_prior(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(&[], &[PLANES_RAW])?;
    let request: WasmReduceInkPriorRequestV3 = deserialize_json_slice(
        frame.request_json,
        "scan-cleanup WASM ink prior reduce request",
    )?;
    for sample in request.samples.iter().flatten() {
        sample.validate().map_err(invalid)?;
    }
    let prior = DocumentInkPrior::from_page_samples(request.samples.into_iter().flatten());
    let details = WasmReduceInkPriorDetailsV3 {
        document_ink_prior: ResolvedDocumentInkPrior::from_option(prior),
    };
    encode_result(&[], &serde_json::to_vec(&details)?, Vec::new())
}

/// Parses a binary Netpbm (`P5` PGM or `P6` PPM, maxval 255) header without
/// copying pixel bytes, returning `(width, height, channels, pixel_offset)`.
fn parse_pnm_for_ml(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<Option<(usize, usize, usize, usize)>, NativeError> {
    if bytes.len() < 4 || (bytes[0] != b'P') || (bytes[1] != b'5' && bytes[1] != b'6') {
        return Ok(None);
    }
    let channels = if bytes[1] == b'5' { 1usize } else { 3usize };
    let mut pos = 2usize;
    let skip_ws_and_comments = |pos: &mut usize| {
        while *pos < bytes.len() {
            let b = bytes[*pos];
            if b.is_ascii_whitespace() {
                *pos += 1;
            } else if b == b'#' {
                while *pos < bytes.len() && bytes[*pos] != b'\n' {
                    *pos += 1;
                }
            } else {
                break;
            }
        }
    };
    let read_token = |pos: &mut usize| -> Result<u32, NativeError> {
        skip_ws_and_comments(pos);
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == start {
            return Err(invalid("Malformed Netpbm header in OCR layout raster"));
        }
        std::str::from_utf8(&bytes[start..*pos])
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or_else(|| invalid("Invalid integer in Netpbm OCR layout header"))
    };
    let width = read_token(&mut pos)?;
    let height = read_token(&mut pos)?;
    let maxval = read_token(&mut pos)?;
    if width == 0 || height == 0 || maxval != 255 {
        return Err(invalid(
            "Unsupported Netpbm dimensions or maxval in OCR layout raster",
        ));
    }
    if width > max_dimension
        || height > max_dimension
        || (width as u64).saturating_mul(height as u64) > max_pixels
    {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            format!("OCR layout raster dimensions {width}x{height} exceed native limits"),
        ));
    }
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return Err(invalid("Truncated Netpbm header in OCR layout raster"));
    }
    pos += 1;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(channels))
        .ok_or_else(|| invalid("OCR layout raster size overflow"))?;
    if bytes.len().saturating_sub(pos) < expected {
        return Err(invalid(
            "Truncated Netpbm pixel payload in OCR layout raster",
        ));
    }
    Ok(Some((width as usize, height as usize, channels, pos)))
}

fn run_analyze_ocr_layout(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(&[ATTACHMENT_INPUT], &[PLANES_RAW])?;
    let request: WasmAnalyzeOcrLayoutRequestV3 = deserialize_json_slice(
        frame.request_json,
        "scan-cleanup WASM OCR layout analysis request",
    )?;
    let input_bytes = frame.required(ATTACHMENT_INPUT, "input raster")?;
    let analysis = if let Some((width, height, channels, offset)) = parse_pnm_for_ml(
        input_bytes,
        crate::DEFAULT_MAX_PIXELS,
        crate::DEFAULT_MAX_DIMENSION,
    )? {
        let pixels = &input_bytes[offset..];
        if channels == 1 {
            evb_ml::page_layout::analyze_page_layout_gray(width, height, |x, y| {
                pixels[y * width + x]
            })
        } else {
            evb_ml::page_layout::analyze_page_layout(width, height, |x, y| {
                let idx = (y * width + x) * 3;
                [pixels[idx], pixels[idx + 1], pixels[idx + 2]]
            })
        }
    } else {
        let decoded = decode_raster(request.source_page_index, "Input", input_bytes, |bytes| {
            raster::decode_image_bytes(
                bytes,
                crate::DEFAULT_MAX_PIXELS,
                crate::DEFAULT_MAX_DIMENSION,
            )
        })?;
        let width = decoded.rgb.width();
        let height = decoded.rgb.height();
        let data = decoded.rgb.data();
        evb_ml::page_layout::analyze_page_layout(width, height, |x, y| {
            let idx = (y * width + x) * 3;
            [data[idx], data[idx + 1], data[idx + 2]]
        })
    };
    encode_result(&[], &serde_json::to_vec(&analysis)?, Vec::new())
}

fn validate_table_crop_box(
    bbox: [f32; 4],
    width: usize,
    height: usize,
) -> Result<(usize, usize, usize, usize), NativeError> {
    if !bbox.iter().all(|v| v.is_finite())
        || bbox[0] < 0.0
        || bbox[1] < 0.0
        || bbox[2] > 1.0
        || bbox[3] > 1.0
        || bbox[0] >= bbox[2]
        || bbox[1] >= bbox[3]
    {
        return Err(invalid(
            "Table grid analysis requires a valid normalized tableBbox",
        ));
    }
    let x1 = ((bbox[0] * width as f32).floor() as isize).clamp(0, width.saturating_sub(1) as isize)
        as usize;
    let y1 = ((bbox[1] * height as f32).floor() as isize)
        .clamp(0, height.saturating_sub(1) as isize) as usize;
    let x2 = ((bbox[2] * width as f32).ceil() as isize).clamp((x1 + 1) as isize, width as isize)
        as usize;
    let y2 = ((bbox[3] * height as f32).ceil() as isize).clamp((y1 + 1) as isize, height as isize)
        as usize;
    Ok((x1, y1, x2 - x1, y2 - y1))
}

fn run_analyze_table_grid(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(&[ATTACHMENT_INPUT], &[PLANES_RAW])?;
    let request: WasmAnalyzeTableGridRequestV3 = deserialize_json_slice(
        frame.request_json,
        "scan-cleanup WASM table grid analysis request",
    )?;
    for word in &request.words {
        if !word.bbox.iter().all(|v| v.is_finite())
            || word.bbox[0] < 0.0
            || word.bbox[1] < 0.0
            || word.bbox[2] > 1.0
            || word.bbox[3] > 1.0
            || word.bbox[0] >= word.bbox[2]
            || word.bbox[1] >= word.bbox[3]
        {
            return Err(invalid("Table grid word box must be finite and within [0, 1]").into());
        }
    }
    let input_bytes = frame.required(ATTACHMENT_INPUT, "input raster")?;
    let analysis = if let Some((width, height, channels, offset)) = parse_pnm_for_ml(
        input_bytes,
        crate::DEFAULT_MAX_PIXELS,
        crate::DEFAULT_MAX_DIMENSION,
    )? {
        let (cx, cy, cw, ch) = validate_table_crop_box(request.table_bbox, width, height)?;
        let pixels = &input_bytes[offset..];
        if channels == 1 {
            evb_ml::table_grid::analyze_table_grid(
                cw,
                ch,
                |x, y| {
                    let v = pixels[(cy + y) * width + (cx + x)];
                    [v, v, v]
                },
                &request.words,
            )
        } else {
            evb_ml::table_grid::analyze_table_grid(
                cw,
                ch,
                |x, y| {
                    let idx = ((cy + y) * width + (cx + x)) * 3;
                    [pixels[idx], pixels[idx + 1], pixels[idx + 2]]
                },
                &request.words,
            )
        }
    } else {
        let decoded = decode_raster(request.source_page_index, "Input", input_bytes, |bytes| {
            raster::decode_image_bytes(
                bytes,
                crate::DEFAULT_MAX_PIXELS,
                crate::DEFAULT_MAX_DIMENSION,
            )
        })?;
        let width = decoded.rgb.width();
        let height = decoded.rgb.height();
        let (cx, cy, cw, ch) = validate_table_crop_box(request.table_bbox, width, height)?;
        let data = decoded.rgb.data();
        evb_ml::table_grid::analyze_table_grid(
            cw,
            ch,
            |x, y| {
                let idx = ((cy + y) * width + (cx + x)) * 3;
                [data[idx], data[idx + 1], data[idx + 2]]
            },
            &request.words,
        )
    };
    encode_result(&[], &serde_json::to_vec(&analysis)?, Vec::new())
}

fn run_detect_orientation(frame: &RequestFrame<'_>) -> Result<Vec<u8>, Box<dyn Error>> {
    frame.admit(&[ATTACHMENT_INPUT], &[PLANES_RAW])?;
    let request: WasmDetectOrientationRequestV3 = deserialize_json_slice(
        frame.request_json,
        "scan-cleanup WASM orientation detection request",
    )?;
    let input_bytes = frame.required(ATTACHMENT_INPUT, "input raster")?;
    let prediction = if let Some((width, height, channels, offset)) = parse_pnm_for_ml(
        input_bytes,
        crate::DEFAULT_MAX_PIXELS,
        crate::DEFAULT_MAX_DIMENSION,
    )? {
        let pixels = &input_bytes[offset..];
        if channels == 1 {
            evb_ml::orientation::detect_page_orientation_gray(width, height, |x, y| {
                pixels[y * width + x]
            })
        } else {
            evb_ml::orientation::detect_page_orientation(width, height, |x, y| {
                let idx = (y * width + x) * 3;
                [pixels[idx], pixels[idx + 1], pixels[idx + 2]]
            })
        }
    } else {
        let decoded = decode_raster(request.source_page_index, "Input", input_bytes, |bytes| {
            raster::decode_image_bytes(
                bytes,
                crate::DEFAULT_MAX_PIXELS,
                crate::DEFAULT_MAX_DIMENSION,
            )
        })?;
        let width = decoded.rgb.width();
        let height = decoded.rgb.height();
        let data = decoded.rgb.data();
        evb_ml::orientation::detect_page_orientation(width, height, |x, y| {
            let idx = (y * width + x) * 3;
            [data[idx], data[idx + 1], data[idx + 2]]
        })
    };
    encode_result(&[], &serde_json::to_vec(&prediction)?, Vec::new())
}

fn encode_result(
    page_json: &[u8],
    details_json: &[u8],
    outputs: Vec<FrameOutput>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    encode_result_with_limit(page_json, details_json, outputs, MAX_OUTPUT_BYTES)
}

fn encode_result_with_limit(
    page_json: &[u8],
    details_json: &[u8],
    outputs: Vec<FrameOutput>,
    max_output_bytes: usize,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let too_large = || {
        NativeError::new(
            NativeErrorCode::TooLarge,
            "Scan-cleanup WASM output exceeds the admission ceiling",
        )
    };
    let mut total = RESULT_HEADER_BYTES
        .checked_add(page_json.len())
        .and_then(|total| total.checked_add(details_json.len()))
        .ok_or_else(too_large)?;
    for output in &outputs {
        total = total
            .checked_add(OUTPUT_HEADER_BYTES)
            .and_then(|total| total.checked_add(output.metadata_json.len()))
            .ok_or_else(too_large)?;
        for plane in &output.planes {
            total = total
                .checked_add(PLANE_HEADER_BYTES)
                .and_then(|total| total.checked_add(plane.data.len()))
                .ok_or_else(too_large)?;
        }
    }
    if total > max_output_bytes {
        return Err(too_large().into());
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(total).map_err(|_| too_large())?;
    write_len(&mut bytes, page_json.len())?;
    write_len(&mut bytes, details_json.len())?;
    write_len(&mut bytes, outputs.len())?;
    bytes.extend_from_slice(page_json);
    bytes.extend_from_slice(details_json);
    for output in outputs {
        let FrameOutput {
            metadata_json,
            planes,
        } = output;
        write_len(&mut bytes, metadata_json.len())?;
        write_len(&mut bytes, planes.len())?;
        bytes.extend_from_slice(&metadata_json);
        drop(metadata_json);
        for plane in planes {
            for value in [plane.role, plane.kind, plane.encoding] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            write_len(&mut bytes, plane.width)?;
            write_len(&mut bytes, plane.height)?;
            write_len(&mut bytes, plane.data.len())?;
            bytes.extend_from_slice(&plane.data);
            drop(plane);
        }
    }
    Ok(bytes)
}

fn write_len(bytes: &mut Vec<u8>, value: usize) -> Result<(), NativeError> {
    let value = u32::try_from(value).map_err(|_| {
        NativeError::new(
            NativeErrorCode::TooLarge,
            "Scan-cleanup WASM output field exceeds 32 bits",
        )
    })?;
    bytes.extend_from_slice(&value.to_le_bytes());
    Ok(())
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn take<'a>(request: &'a [u8], offset: &mut usize, len: usize) -> Result<&'a [u8], NativeError> {
    let end = offset
        .checked_add(len)
        .filter(|end| *end <= request.len())
        .ok_or_else(|| invalid("Truncated scan-cleanup WASM request"))?;
    let bytes = &request[*offset..end];
    *offset = end;
    Ok(bytes)
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn read_u32(request: &[u8], offset: &mut usize) -> Result<u32, NativeError> {
    let bytes = take(request, offset, U32_BYTES)?;
    Ok(u32::from_le_bytes(
        bytes.try_into().expect("took exactly four bytes"),
    ))
}

#[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
fn read_len(request: &[u8], offset: &mut usize) -> Result<usize, NativeError> {
    usize::try_from(read_u32(request, offset)?)
        .map_err(|_| invalid("Scan-cleanup WASM request length exceeds the address space"))
}

#[cfg(test)]
#[path = "wasm_tests.rs"]
mod tests;

#[cfg(test)]
mod preview_cache_tests {
    use super::*;
    use crate::io::png::encode_gray;

    fn preview_cache_snapshot() -> (Option<SourceFingerprint>, usize, usize) {
        with_preview_cache(|slot| match &slot.cached {
            Some(cache) => {
                let lru = cache.shared.lock().unwrap();
                (Some(cache.source.clone()), lru.len(), lru.resident_bytes())
            }
            None => (None, 0, 0),
        })
    }

    fn synthetic_page_png(left_block: bool) -> Vec<u8> {
        let mut image = GrayImage::new(160, 100, 246);
        let x_range = if left_block { 20..76 } else { 84..140 };
        for y in 18..82 {
            for x in x_range.clone() {
                if (x % 11 < 3 && y % 9 < 6) || y % 16 < 2 {
                    image.set(x, y, 22);
                }
            }
        }
        encode_gray(&image).unwrap()
    }

    fn render_options(overrides: serde_json::Value) -> serde_json::Value {
        let mut options = serde_json::to_value(CleanupOptions::default()).unwrap();
        for (key, value) in overrides.as_object().unwrap() {
            options[key] = value.clone();
        }
        options
    }

    fn render_preview_bytes(input: &[u8], options: serde_json::Value) -> Vec<u8> {
        let metadata = serde_json::to_vec(&serde_json::json!({
            "options": options,
            "sourcePageIndex": 0,
            "canvasScope": "page",
            "renderMode": "preview",
        }))
        .unwrap();
        execute_request(Request {
            operation: RequestOperation::RenderPage,
            plane_encoding: PlaneEncoding::Encoded,
            metadata: &metadata,
            attachments: &[(Attachment::Input, input)],
        })
        .unwrap()
    }

    #[test]
    fn preview_cache_reuses_analysis_across_tweaks_and_matches_cold_output() {
        clear_preview_cache();
        let input = synthetic_page_png(true);

        let first_options = render_options(serde_json::json!({
            "outputMode": "bw",
            "layout": "force-single",
            "matchPageSize": false,
            "despeckleLevel": "cautious",
            "margins": {"leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5},
        }));
        let _first = render_preview_bytes(&input, first_options);
        let (first_fp, first_entries, first_bytes) = preview_cache_snapshot();
        assert!(first_fp.is_some());
        assert!(
            first_entries > 0,
            "preview should populate persistent cache"
        );
        assert!(first_bytes > 0);

        let tweaked_options = render_options(serde_json::json!({
            "outputMode": "bw",
            "layout": "force-single",
            "matchPageSize": false,
            "despeckleLevel": "aggressive",
            "margins": {"leftMm": 14, "topMm": 10, "rightMm": 14, "bottomMm": 10},
        }));
        let warm_tweaked = render_preview_bytes(&input, tweaked_options.clone());
        let (second_fp, second_entries, second_bytes) = preview_cache_snapshot();
        assert_eq!(second_fp, first_fp, "same raster must keep cache resident");
        assert!(second_entries >= first_entries);
        assert!(second_bytes > 0);

        clear_preview_cache();
        let cold_tweaked = render_preview_bytes(&input, tweaked_options);
        assert_eq!(
            warm_tweaked, cold_tweaked,
            "warm cached preview must be bit-identical to a cold preview"
        );
        clear_preview_cache();
    }

    #[test]
    fn preview_cache_isolates_different_rasters_at_same_source_page_index() {
        clear_preview_cache();
        let input_a = synthetic_page_png(true);
        let input_b = synthetic_page_png(false);
        let options = render_options(serde_json::json!({
            "outputMode": "bw",
            "layout": "force-single",
            "matchPageSize": false,
        }));

        let out_a = render_preview_bytes(&input_a, options.clone());
        let (fp_a, entries_a, _) = preview_cache_snapshot();
        assert!(fp_a.is_some());
        assert!(entries_a > 0);

        let out_b_after_a = render_preview_bytes(&input_b, options.clone());
        let (fp_b, entries_b, _) = preview_cache_snapshot();
        assert!(fp_b.is_some());
        assert_ne!(fp_a, fp_b);
        assert!(entries_b > 0);
        assert_ne!(out_a, out_b_after_a);

        clear_preview_cache();
        let out_b_cold = render_preview_bytes(&input_b, options);
        assert_eq!(
            out_b_after_a, out_b_cold,
            "different raster at same page index must never reuse prior page's analysis"
        );
        clear_preview_cache();
    }

    #[test]
    fn final_render_and_non_render_operations_clear_persistent_preview_cache() {
        clear_preview_cache();
        let input = synthetic_page_png(true);
        let options = render_options(serde_json::json!({
            "outputMode": "bw",
            "layout": "force-single",
            "matchPageSize": false,
        }));

        let _ = render_preview_bytes(&input, options.clone());
        let (_, entries, bytes) = preview_cache_snapshot();
        assert!(entries > 0);
        assert!(bytes > 0);

        let final_metadata = serde_json::to_vec(&serde_json::json!({
            "options": options,
            "sourcePageIndex": 0,
            "canvasScope": "page",
            "renderMode": "final",
        }))
        .unwrap();
        execute_request(Request {
            operation: RequestOperation::RenderPage,
            plane_encoding: PlaneEncoding::Encoded,
            metadata: &final_metadata,
            attachments: &[(Attachment::Input, &input)],
        })
        .unwrap();
        let (fp_after_final, entries_after_final, bytes_after_final) = preview_cache_snapshot();
        assert!(fp_after_final.is_none());
        assert_eq!(entries_after_final, 0);
        assert_eq!(bytes_after_final, 0);

        // Repopulate via preview, then verify OP_ANALYZE_PAGE clears it.
        let _ = render_preview_bytes(&input, options.clone());
        assert!(preview_cache_snapshot().1 > 0);

        let analyze_metadata = serde_json::to_vec(&serde_json::json!({
            "options": options,
            "sourcePageIndex": 0,
            "canvasScope": "page",
        }))
        .unwrap();
        execute_request(Request {
            operation: RequestOperation::AnalyzePage,
            plane_encoding: PlaneEncoding::Raw,
            metadata: &analyze_metadata,
            attachments: &[(Attachment::Input, &input)],
        })
        .unwrap();
        let (fp_after_analyze, entries_after_analyze, bytes_after_analyze) =
            preview_cache_snapshot();
        assert!(fp_after_analyze.is_none());
        assert_eq!(entries_after_analyze, 0);
        assert_eq!(bytes_after_analyze, 0);

        // Repopulate via preview, then verify OP_REDUCE_INK_PRIOR clears it.
        let _ = render_preview_bytes(&input, options);
        assert!(preview_cache_snapshot().1 > 0);

        let reduce_metadata = serde_json::to_vec(&serde_json::json!({
            "samples": [],
        }))
        .unwrap();
        execute_request(Request {
            operation: RequestOperation::ReduceInkPrior,
            plane_encoding: PlaneEncoding::Raw,
            metadata: &reduce_metadata,
            attachments: &[],
        })
        .unwrap();
        let (fp_after_reduce, entries_after_reduce, bytes_after_reduce) = preview_cache_snapshot();
        assert!(fp_after_reduce.is_none());
        assert_eq!(entries_after_reduce, 0);
        assert_eq!(bytes_after_reduce, 0);
    }

    #[test]
    fn ocr_mode_bypasses_and_clears_preview_cache_and_orientation_details_never_go_stale() {
        clear_preview_cache();
        let input = synthetic_page_png(true);
        let preview_options = render_options(serde_json::json!({
            "outputMode": "bw",
            "layout": "force-single",
            "matchPageSize": false,
        }));

        let parse_details_json = |frame: &[u8]| -> String {
            let page_len = u32::from_le_bytes(frame[0..4].try_into().unwrap()) as usize;
            let details_len = u32::from_le_bytes(frame[4..8].try_into().unwrap()) as usize;
            let start = RESULT_HEADER_BYTES + page_len;
            String::from_utf8(frame[start..start + details_len].to_vec()).unwrap()
        };

        // 1. Warm preview without orientation -> empty detailsJson, cache populated.
        let warm_no_orient = render_preview_bytes(&input, preview_options.clone());
        assert_eq!(parse_details_json(&warm_no_orient), "");
        let (fp_before, entries_before, _) = preview_cache_snapshot();
        assert!(fp_before.is_some());
        assert!(entries_before > 0);

        // 2. Warm preview hit WITH detectOrientation=true -> non-empty detailsJson
        // carrying fresh orientation while reusing the same cache slot.
        let orient_metadata = serde_json::to_vec(&serde_json::json!({
            "options": preview_options,
            "sourcePageIndex": 0,
            "canvasScope": "page",
            "renderMode": "preview",
            "detectOrientation": true,
        }))
        .unwrap();
        let warm_with_orient = execute_request(Request {
            operation: RequestOperation::RenderPage,
            plane_encoding: PlaneEncoding::Encoded,
            metadata: &orient_metadata,
            attachments: &[(Attachment::Input, &input)],
        })
        .unwrap();
        let orient_details: serde_json::Value =
            serde_json::from_str(&parse_details_json(&warm_with_orient)).unwrap();
        assert!(
            orient_details.get("orientation").is_some(),
            "warm preview hit with detectOrientation=true must emit orientation details"
        );
        assert_eq!(preview_cache_snapshot().0, fp_before);

        // 3. Subsequent preview WITHOUT detectOrientation -> empty detailsJson again.
        let warm_no_orient_again = render_preview_bytes(&input, preview_options);
        assert_eq!(parse_details_json(&warm_no_orient_again), "");
        assert_eq!(warm_no_orient_again, warm_no_orient);

        // 4. OCR preview request bypasses and clears the persistent preview cache.
        let ocr_options = render_options(serde_json::json!({
            "outputMode": "bw",
            "layout": "force-single",
            "matchPageSize": false,
            "cropContent": false,
            "normalizeIllumination": false,
            "ocrMode": true,
        }));
        let ocr_metadata = serde_json::to_vec(&serde_json::json!({
            "options": ocr_options,
            "sourcePageIndex": 0,
            "canvasScope": "page",
            "renderMode": "preview",
            "detectOrientation": true,
        }))
        .unwrap();
        let ocr_frame = execute_request(Request {
            operation: RequestOperation::RenderPage,
            plane_encoding: PlaneEncoding::Raw,
            metadata: &ocr_metadata,
            attachments: &[(Attachment::Input, &input)],
        })
        .unwrap();
        let ocr_details: serde_json::Value =
            serde_json::from_str(&parse_details_json(&ocr_frame)).unwrap();
        assert!(ocr_details.get("orientation").is_some());
        let (fp_after_ocr, entries_after_ocr, bytes_after_ocr) = preview_cache_snapshot();
        assert!(fp_after_ocr.is_none());
        assert_eq!(entries_after_ocr, 0);
        assert_eq!(bytes_after_ocr, 0);
    }

    #[test]
    fn fused_render_page_layout_matches_standalone_analyze_ocr_layout() {
        clear_preview_cache();
        let input = synthetic_page_png(true);
        let ocr_options = render_options(serde_json::json!({
            "outputMode": "grayscale",
            "layout": "force-single",
            "matchPageSize": false,
            "cropContent": false,
            "normalizeIllumination": false,
            "ocrMode": true,
            "ocrPolarityOnly": true,
        }));
        let render_metadata = serde_json::to_vec(&serde_json::json!({
            "options": ocr_options,
            "sourcePageIndex": 0,
            "canvasScope": "page",
            "renderMode": "preview",
            "detectOrientation": true,
            "analyzeLayout": true,
        }))
        .unwrap();
        let render_frame = execute_request(Request {
            operation: RequestOperation::RenderPage,
            plane_encoding: PlaneEncoding::Encoded,
            metadata: &render_metadata,
            attachments: &[(Attachment::Input, &input)],
        })
        .unwrap();

        let page_len = u32::from_le_bytes(render_frame[0..4].try_into().unwrap()) as usize;
        let details_len = u32::from_le_bytes(render_frame[4..8].try_into().unwrap()) as usize;
        let details_start = RESULT_HEADER_BYTES + page_len;
        let details: serde_json::Value =
            serde_json::from_slice(&render_frame[details_start..details_start + details_len])
                .unwrap();
        assert!(details.get("orientation").is_some());
        let fused_layout = details
            .get("layoutAnalysis")
            .expect("fused render-page must emit layoutAnalysis on upright page");
        assert!(!fused_layout.is_null());

        // Extract the encoded composite plane from the render result frame and
        // run standalone OP_ANALYZE_OCR_LAYOUT on it; outputs must match identically.
        let mut offset = details_start + details_len;
        let out_meta_len =
            u32::from_le_bytes(render_frame[offset..offset + 4].try_into().unwrap()) as usize;
        offset += OUTPUT_HEADER_BYTES + out_meta_len;
        let plane_data_len =
            u32::from_le_bytes(render_frame[offset + 20..offset + 24].try_into().unwrap()) as usize;
        offset += PLANE_HEADER_BYTES;
        let encoded_plane = &render_frame[offset..offset + plane_data_len];

        let layout_metadata = serde_json::to_vec(&serde_json::json!({
            "sourcePageIndex": 0,
        }))
        .unwrap();
        let standalone_frame = execute_request(Request {
            operation: RequestOperation::AnalyzeOcrLayout,
            plane_encoding: PlaneEncoding::Raw,
            metadata: &layout_metadata,
            attachments: &[(Attachment::Input, encoded_plane)],
        })
        .unwrap();
        let s_page_len = u32::from_le_bytes(standalone_frame[0..4].try_into().unwrap()) as usize;
        let s_details_len = u32::from_le_bytes(standalone_frame[4..8].try_into().unwrap()) as usize;
        let s_start = RESULT_HEADER_BYTES + s_page_len;
        let standalone_layout: serde_json::Value =
            serde_json::from_slice(&standalone_frame[s_start..s_start + s_details_len]).unwrap();

        assert_eq!(
            fused_layout, &standalone_layout,
            "fused render-page PageLayoutNet output must be identical to standalone op 6"
        );
    }
}
