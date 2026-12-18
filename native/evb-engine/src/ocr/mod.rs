//! S9 native searchable-PDF OCR job orchestration.
//!
//! Runs existing-text selection, optional preflight (`selectOnly`), sparse PDF
//! source-DPI probing and rasterization, scan-cleanup preprocessing, `evb-ml`
//! orientation/layout/table analysis, `evb-ocr` recognition with `evb-ocr-policy`
//! quality decisions (early print, multilingual fusion, Syriac reread, bridged
//! column re-OCR, empty-replacement guard), D7 per-page scratch resume, and
//! batched incremental text-layer writing directly to scratch `"output"`.
mod preprocess;
mod raster;
mod recognize;

use evb_native_support::{job::Host, NativeError, NativeErrorCode};
use evb_ocr_policy::{
    layer::Layer,
    raster as policy_raster,
    recognition::{self, Options as PolicyRecognitionOptions},
    selection::{self, Policy as PolicySupersession, Request as PolicyPageRequest, Visibility},
};
use evb_pdf_page_ops::ocr_job::{write_searchable_pdf, OcrPdfSession, PageVisibility};
use recognize::{recognize_page_cpu, ModelStore, PageCpuOutcome, PageRecognizeConfig};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum OcrOutcome {
    Written,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OcrReport {
    pub outcome: OcrOutcome,
    pub page_count: u32,
    pub requested_pages: u32,
    pub recognized_pages: u32,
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

    let selected = run_existing_text_selection(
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
        let config = PageRecognizeConfig {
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
            for page in &pages_to_recognize {
                host.progress(completed, requested_pages)?;
                if let Ok(Some(dpi)) = pdf.page_source_dpi(page.page_number) {
                    source_dpi_by_page.insert(page.page_number, dpi);
                    finest_source_dpi = Some(finest_source_dpi.map_or(dpi, |cur| cur.max(dpi)));
                }
            }
        }
        let extraction_dpi =
            policy_raster::extraction_dpi(options.render_dpi.map(f64::from).or(finest_source_dpi));

        // Group pages stably by engine recipe key so warm recognizers stay hot.
        let ordered = order_pages_by_recipe(pages_to_recognize);
        let mut cursor = 0usize;
        while cursor < ordered.len() {
            host.progress(completed, requested_pages)?;
            let window_size = host.workers().max(1).min(ordered.len() - cursor);
            let window = &ordered[cursor..cursor + window_size];
            cursor += window_size;

            // Stage 1 (calling thread): prepare owned page rasters/slices from Host.
            let mut prepared_work = Vec::with_capacity(window.len());
            for page in window {
                let page_dpi = policy_raster::page_dpi(
                    extraction_dpi,
                    source_dpi_by_page.get(&page.page_number).copied(),
                );
                let mut init_diags = Vec::new();
                if page_dpi < extraction_dpi {
                    init_diags.push(OcrDiagnostic {
                        code: OcrDiagnosticCode::SourceDpiLimited,
                        severity: OcrDiagnosticSeverity::Info,
                        page_number: Some(page.page_number),
                        message: format!(
                            "Used {page_dpi} DPI instead of {extraction_dpi} DPI to avoid upscaling the embedded page image"
                        ),
                    });
                }
                match pdf.prepare_page_raster(page.page_number, page_dpi) {
                    Ok(prepared) => prepared_work.push((page, page_dpi, init_diags, Ok(prepared))),
                    Err(err) => {
                        prepared_work.push((page, page_dpi, init_diags, Err(err.to_string())))
                    }
                }
            }

            // Stage 2 (CPU workers): run recognition in parallel over owned data.
            let outcomes = run_window_cpu(prepared_work, &config, &model_store, window_size);

            // Stage 3 (calling thread): handle optional upsample re-renders,
            // checkpoint completed pages, isolate failures, and report progress.
            for (page, init_diags, result) in outcomes {
                let final_result = match result {
                    Ok(PageCpuOutcome::Done(checkpoint)) => Ok(*checkpoint),
                    Ok(PageCpuOutcome::NeedsUpsample {
                        lifted_dpi,
                        detected_turn,
                    }) => match pdf.prepare_page_raster(page.page_number, lifted_dpi) {
                        Ok(prepared) => match recognize_page_cpu(
                            page,
                            prepared,
                            lifted_dpi,
                            1,
                            detected_turn,
                            init_diags,
                            &config,
                            &model_store,
                        ) {
                            Ok(PageCpuOutcome::Done(checkpoint)) => Ok(*checkpoint),
                            Ok(PageCpuOutcome::NeedsUpsample { .. }) => {
                                Err("Unexpected second OCR upsample request".to_owned())
                            }
                            Err(err) => Err(err),
                        },
                        Err(err) => Err(err.to_string()),
                    },
                    Err(err) => Err(err),
                };

                match final_result {
                    Ok(checkpoint) => {
                        let bytes = serde_json::to_vec(&checkpoint)?;
                        host.checkpoint(&checkpoint_name(page.page_number), &bytes)?;
                        diagnostics.extend(checkpoint.diagnostics);
                        if checkpoint.layer.is_some() {
                            accepted_pages.push(page.page_number);
                        }
                    }
                    Err(err) => {
                        errors.push(format!("Page {}: {err}", page.page_number));
                    }
                }
                completed = completed.saturating_add(1);
                host.progress(completed, requested_pages)?;
            }
        }
    }

    drop(pdf);

    if accepted_pages.is_empty() {
        host.progress(requested_pages, requested_pages)?;
        return Ok(build_empty_report(
            page_count,
            requested_pages,
            had_target_pages,
            warnings,
            errors,
            diagnostics,
        ));
    }

    accepted_pages.sort_unstable();
    accepted_pages.dedup();
    let recognized_pages = u32::try_from(accepted_pages.len())
        .map_err(|_| invalid_request("Recognized page count exceeds u32 range"))?;

    let (written_page_count, sha256) = write_searchable_pdf(host, &accepted_pages, |index| {
        let page_number = accepted_pages[index];
        let checkpoint = restore_checkpoint(host, page_number)?
            .ok_or_else(|| format!("Missing OCR checkpoint for page {page_number}"))?;
        let layer = checkpoint
            .layer
            .ok_or_else(|| format!("Empty OCR checkpoint layer for page {page_number}"))?;
        Ok(serde_json::to_vec(&layer)?)
    })?;

    host.progress(requested_pages, requested_pages)?;

    let (completion_messages, omitted_count) =
        collect_completion_messages(warnings, errors, &diagnostics);
    Ok(OcrReport {
        outcome: OcrOutcome::Written,
        page_count: written_page_count,
        requested_pages,
        recognized_pages,
        needed_models: Vec::new(),
        optional_models: Vec::new(),
        errors: completion_messages,
        diagnostics: diagnostics.items,
        omitted_count,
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
                    painted_text_boxes: Vec::new(),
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
                    painted_text_boxes: Vec::new(),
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
                        painted_text_boxes: Vec::new(),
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
                    painted_text_boxes: Vec::new(),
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
) -> Result<Vec<PolicyPageRequest>> {
    let page_numbers: Vec<u32> = requested.iter().map(|p| p.page_number).collect();
    let visibility_map: HashMap<u32, Visibility> = match pdf.inspect_text_visibility(&page_numbers)
    {
        Ok(pages) => pages
            .into_iter()
            .map(|p: PageVisibility| {
                (
                    p.page_number,
                    Visibility {
                        evb_ocr_layer: p.evb_ocr_layer,
                        painted_text: p.painted_text,
                        hidden_text: p.hidden_text,
                        uncertain: p.uncertain,
                        unsupported: p.unsupported,
                        image_coverage: p.image_coverage,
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

    let texts = pdf.probe_page_texts(&page_numbers).unwrap_or_default();

    // Probe painted-text suppression boxes only for candidate hybrid pages.
    let mut fresh_hybrid = Vec::new();
    let mut repeat_hybrid = Vec::new();
    for page in &requested {
        let Some(vis) = visibility_map.get(&page.page_number) else {
            continue;
        };
        if !vis.painted_text || vis.unsupported.is_some() {
            continue;
        }
        let Some(text) = texts.get(&page.page_number) else {
            continue;
        };
        if !selection::classify(text, vis, &page.languages).should_ocr(supersession_policy) {
            continue;
        }
        if vis.evb_ocr_layer {
            repeat_hybrid.push(page.page_number);
        } else {
            fresh_hybrid.push(page.page_number);
        }
    }

    let mut text_boxes = if fresh_hybrid.is_empty() {
        HashMap::new()
    } else {
        pdf.probe_painted_text_boxes(None, &fresh_hybrid)
            .unwrap_or_default()
    };

    if !repeat_hybrid.is_empty() {
        if let Ok(increment) = pdf.strip_evb_ocr_increment(&repeat_hybrid) {
            if !increment.is_empty() {
                if let Ok(repeat_boxes) =
                    pdf.probe_painted_text_boxes(Some(&increment), &repeat_hybrid)
                {
                    text_boxes.extend(repeat_boxes);
                }
            }
        }
    }

    let selection_result = selection::select(selection::SelectionInput {
        pages: requested,
        supersession_policy,
        visibility: visibility_map,
        texts,
        text_boxes,
    });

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

    Ok(selection_result.pages)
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
    let (needed, optional) = collect_selection_models(pages);
    let mut wanted: HashSet<&str> = HashSet::new();
    for code in needed.iter().chain(optional.iter()) {
        wanted.insert(code.as_str());
    }
    let mut raw = HashMap::new();
    for (idx, code) in model_names.iter().enumerate() {
        if wanted.contains(code.as_str()) && !raw.contains_key(code) {
            raw.insert(code.clone(), Arc::new(host.input(idx + 1)?));
        }
    }
    Ok(ModelStore::new(raw))
}

fn restore_checkpoint(host: &impl Host, page_number: u32) -> Result<Option<OcrCheckpoint>> {
    let Some(bytes) = host.scratch(&checkpoint_name(page_number))? else {
        return Ok(None);
    };
    let Ok(checkpoint) = serde_json::from_slice::<OcrCheckpoint>(&bytes) else {
        return Ok(None);
    };
    if checkpoint.version != CHECKPOINT_VERSION || checkpoint.page_number != page_number {
        return Ok(None);
    }
    Ok(Some(checkpoint))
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

type PreparedWindowItem<'a> = (
    &'a PolicyPageRequest,
    f64,
    Vec<OcrDiagnostic>,
    std::result::Result<evb_pdf_page_ops::ocr_job::PreparedOcrPageRaster, String>,
);

type WindowOutcome<'a> = (
    &'a PolicyPageRequest,
    Vec<OcrDiagnostic>,
    std::result::Result<PageCpuOutcome, String>,
);

fn run_window_cpu<'a>(
    work: Vec<PreparedWindowItem<'a>>,
    config: &PageRecognizeConfig,
    models: &ModelStore,
    workers: usize,
) -> Vec<WindowOutcome<'a>> {
    let run_one = |(page, dpi, init_diags, prepared): PreparedWindowItem<'a>| -> WindowOutcome<'a> {
        let result = match prepared {
            Ok(raster) => recognize_page_cpu(
                page,
                raster,
                dpi,
                0,
                None,
                init_diags.clone(),
                config,
                models,
            ),
            Err(err) => Err(err),
        };
        (page, init_diags, result)
    };

    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    if workers > 1 && work.len() > 1 {
        use rayon::prelude::*;
        #[cfg(not(target_family = "wasm"))]
        if let Ok(pool) = rayon::ThreadPoolBuilder::new()
            .num_threads(workers.min(work.len()))
            .build()
        {
            return pool.install(|| work.into_par_iter().map(run_one).collect());
        }
        #[cfg(target_os = "wasi")]
        {
            return work.into_par_iter().map(run_one).collect();
        }
    }

    let _ = workers;
    work.into_iter().map(run_one).collect()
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
    warnings: MessageCollector<String>,
    errors: MessageCollector<String>,
    diagnostics: MessageCollector<OcrDiagnostic>,
) -> OcrReport {
    let has_warning_diag = diagnostics
        .items
        .iter()
        .any(|d| d.severity == OcrDiagnosticSeverity::Warning);
    let has_no_text_diag = diagnostics
        .items
        .iter()
        .any(|d| d.code == OcrDiagnosticCode::NoTextRecognized);
    let no_page_errors = errors.items.is_empty() && errors.omitted == 0;
    let (completion_messages, omitted_count) =
        collect_completion_messages(warnings, errors, &diagnostics);

    if !had_target_pages && !has_warning_diag {
        return OcrReport {
            outcome: OcrOutcome::NoPagesToProcess,
            page_count,
            requested_pages,
            recognized_pages: 0,
            needed_models: Vec::new(),
            optional_models: Vec::new(),
            errors: Vec::new(),
            diagnostics: diagnostics.items,
            omitted_count,
            result_sha256: None,
        };
    }

    if no_page_errors && has_no_text_diag {
        return OcrReport {
            outcome: OcrOutcome::NoTextRecognized,
            page_count,
            requested_pages,
            recognized_pages: 0,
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
