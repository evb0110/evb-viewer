//! One OCR run (section 11.1 items 4 and 7), ported from Electron `runOcrJob.ts`: a select-only
//! preflight of the engine's `ocr` job finds the pages to read and the models they need, the
//! models are made present, the engine recognizes the pages into a searchable copy in job scratch,
//! and the copy is checked before the document may adopt it. Every engine run goes through the
//! process's job supervisor (M19), so a stop kills the engine and removes its scratch.
//!
//! The run never touches the document. Its only result is a validated candidate; the document
//! adopts it through the store (`SharedDocument::finish_ocr`). A stop asked for at model load,
//! during recognition or at validation ends the run with `Cancelled` and no candidate, and the
//! adoption checks the same stop under the store's lock just before it commits.
//!
//! The engine options are the ones Electron's `buildEngineOcrOptions` sends, field for field: the
//! page selection with the language order as chosen, the quality profile, the preprocessing mode,
//! the page segmentation mode when one is set, and the existing-text policy. Nothing here changes
//! pixels, models, language order or decoding.
use super::{
    chooser::{Pages, Policy, Settings},
    models::{self, Cancel, Models},
    registry,
};
use crate::{
    engine,
    jobs::{self, Spec, Supervisor},
    store::drill,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    thread,
};

/// `OCR_PAGE_SELECTION_EXPANSION_LIMIT`: larger selections stay ranges.
const PAGE_LIST_LIMIT: u32 = 5_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Preparing,
    /// Downloading a model, when one is missing.
    Models(Option<models::Progress>),
    Processing {
        done: u32,
        total: u32,
    },
    /// The candidate is checked before the document may adopt it.
    Validating,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: String,
    pub info: bool,
    pub page: Option<u32>,
}

impl Diagnostic {
    /// `ocrDiagnosticMessageKeys`.
    pub fn key(&self) -> Option<&'static str> {
        Some(match self.code.as_str() {
            "OCR_PREPROCESSING_UNAVAILABLE" => "ocr.diagnostic.preprocessingUnavailable",
            "OCR_PREPROCESSING_FAILED" => "ocr.diagnostic.preprocessingFailed",
            "OCR_PREPROCESSING_GEOMETRY_CHANGED" => "ocr.diagnostic.preprocessingGeometryChanged",
            "OCR_SOURCE_DPI_LIMITED" => "ocr.diagnostic.sourceDpiLimited",
            "OCR_EXISTING_TEXT_SKIPPED" => "ocr.diagnostic.existingTextSkipped",
            "OCR_EARLY_PRINT_UNAVAILABLE" => "ocr.diagnostic.earlyPrintUnavailable",
            "OCR_NO_TEXT_RECOGNIZED" => "ocr.diagnostic.noTextRecognized",
            _ => return None,
        })
    }
}

/// Typed reason why a completed OCR output was refused before adoption.
/// Visible notices render through the locale catalogue (`session::outcome`);
/// technical details stay in the diagnostic log (`log_detail`).
#[derive(Clone, Debug, PartialEq)]
pub enum ValidationFailure {
    HashReadFailed {
        kind: std::io::ErrorKind,
    },
    DigestMismatch,
    SourcePageSizesFailed {
        code: String,
        message: String,
    },
    OutputPageSizesFailed {
        code: String,
        message: String,
    },
    PageCountMismatch {
        expected: u32,
        actual: u32,
    },
    PageRotationChanged {
        page: u32,
        expected: i64,
        actual: i64,
    },
    PageSizeChanged {
        page: u32,
        expected_width: f64,
        expected_height: f64,
        actual_width: f64,
        actual_height: f64,
    },
    PageOriginChanged {
        page: u32,
        expected_x: f64,
        expected_y: f64,
        actual_x: f64,
        actual_y: f64,
    },
    PageUserUnitChanged {
        page: u32,
        expected: f64,
        actual: f64,
    },
    PageGeometryChanged {
        page: u32,
    },
}

impl ValidationFailure {
    /// Technical diagnostic detail for the diagnostic log (`app_log`).
    pub fn log_detail(&self) -> String {
        match self {
            Self::HashReadFailed { kind } => format!("could not hash OCR output ({kind})"),
            Self::DigestMismatch => "OCR output digest did not match the engine report".to_owned(),
            Self::SourcePageSizesFailed { code, message } => {
                format!("could not read source page sizes: {code}: {message}")
            }
            Self::OutputPageSizesFailed { code, message } => {
                format!("could not read OCR output page sizes: {code}: {message}")
            }
            Self::PageCountMismatch { expected, actual } => {
                format!("OCR output page count ({actual}) did not match source ({expected})")
            }
            Self::PageRotationChanged {
                page,
                expected,
                actual,
            } => format!("page {page} rotation changed from {expected} to {actual} in OCR output"),
            Self::PageSizeChanged {
                page,
                expected_width,
                expected_height,
                actual_width,
                actual_height,
            } => format!(
                "page {page} size changed from {expected_width:.1}x{expected_height:.1} to {actual_width:.1}x{actual_height:.1} in OCR output"
            ),
            Self::PageOriginChanged {
                page,
                expected_x,
                expected_y,
                actual_x,
                actual_y,
            } => format!(
                "page {page} origin changed from ({expected_x:.1}, {expected_y:.1}) to ({actual_x:.1}, {actual_y:.1}) in OCR output"
            ),
            Self::PageUserUnitChanged {
                page,
                expected,
                actual,
            } => format!("page {page} user unit changed from {expected} to {actual} in OCR output"),
            Self::PageGeometryChanged { page } => {
                format!("page {page} geometry changed in OCR output")
            }
        }
    }
}

/// What the engine reported beside its outcome.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    pub errors: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub omitted: u32,
    pub validation_failure: Option<ValidationFailure>,
}

impl Outline {
    fn from_report(report: &Value) -> Self {
        let strings = |value: &Value| {
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        Self {
            errors: strings(&report["errors"]),
            diagnostics: report["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    Some(Diagnostic {
                        code: item["code"].as_str()?.to_owned(),
                        info: item["severity"] == "info",
                        page: item["pageNumber"].as_u64().map(|page| page as u32),
                    })
                })
                .collect(),
            omitted: report["omittedCount"].as_u64().unwrap_or(0) as u32,
            validation_failure: None,
        }
    }

    /// Technical diagnostic lines for logs and failure detail panes.
    pub fn diagnostic_details(&self) -> Vec<String> {
        let mut details = self.errors.clone();
        if let Some(failure) = &self.validation_failure {
            details.push(failure.log_detail());
        }
        details
    }

    /// `countKeptExistingTextPages`.
    pub fn kept_pages(&self) -> usize {
        self.kept().count()
    }

    /// The pages that were read and seen to have text of their own.
    pub fn pages_with_text(&self) -> impl Iterator<Item = u32> {
        self.kept().filter_map(|d| d.page)
    }

    fn kept(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.info && d.code == "OCR_EXISTING_TEXT_SKIPPED")
    }

    /// Warnings worth showing after a run that wrote text: a page read without words is not one.
    pub fn warnings(&self, wrote: bool) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics
            .iter()
            .filter(move |d| !d.info && !(wrote && d.code == "OCR_NO_TEXT_RECOGNIZED"))
    }
}

/// A searchable copy the engine wrote and the run checked. Its file lives in job scratch until dropped.
pub struct Candidate {
    pub output: jobs::Output,
}

impl Candidate {
    pub fn path(&self) -> &Path {
        &self.output.path
    }
}

pub enum Finish {
    Written(Candidate, Outline),
    /// Every requested page kept its own text.
    NothingToDo(Outline),
    /// The engine read no words, failed, or a step refused; `code` names it for the interface.
    Failed {
        code: String,
        outline: Outline,
    },
    Cancelled,
}

pub enum Event {
    Phase(Phase),
    Finished(Finish),
}

pub struct Request {
    /// The bytes to read: the working revision, or the file as opened.
    pub input: PathBuf,
    pub pages: Pages,
    pub settings: Settings,
    pub owner: jobs::OwnerId,
}

/// A running OCR. Dropping it does not stop the run; `cancel` does.
#[derive(Clone, Default)]
pub struct Handle {
    cancel: Cancel,
    job: jobs::Stop,
}

impl Handle {
    pub fn cancel(&self) {
        self.cancel.cancel();
        self.job.stop();
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.is_cancelled() || self.job.stopped()
    }
}

/// `buildEngineOcrOptions` with `toEngineOcrPageSelection`, as the dialog sends them.
pub fn engine_options(
    pages: &Pages,
    settings: &Settings,
    models: &[&str],
    select_only: bool,
) -> Value {
    let languages = &settings.languages;
    let selection = match pages {
        Pages::All { count } => json!({"kind": "all", "pageCount": count, "languages": languages}),
        Pages::Ranges(ranges) if pages.count() <= PAGE_LIST_LIMIT => json!({
            "kind": "pages",
            "pages": ranges
                .iter()
                .flat_map(|(first, last)| *first..=*last)
                .map(|page| json!({"pageNumber": page, "languages": languages}))
                .collect::<Vec<_>>(),
        }),
        Pages::Ranges(ranges) if ranges.len() == 1 => json!({
            "kind": "range", "firstPage": ranges[0].0, "lastPage": ranges[0].1, "languages": languages,
        }),
        Pages::Ranges(ranges) => json!({
            "kind": "ranges",
            "ranges": ranges.iter().map(|(a, b)| json!({"firstPage": a, "lastPage": b})).collect::<Vec<_>>(),
            "languages": languages,
        }),
    };
    let mut options = json!({
        "pages": selection,
        "models": models,
        "qualityProfile": settings.quality.id(),
        "preprocessingMode": settings.preprocessing.id(),
        "supersessionPolicy": settings.policy.id(),
    });
    if let Some(mode) = settings.segmentation.mode() {
        options["pageSegmentationMode"] = json!(mode);
    }
    // Choosing Replace existing OCR in the dialog is the reader's acknowledgement.
    if settings.policy == Policy::ReplaceAll {
        options["replaceAllAcknowledged"] = json!(true);
    }
    if select_only {
        options["selectOnly"] = json!(true);
    }
    json!({"kind": "ocr", "options": options})
}

#[cfg(test)]
thread_local! {
    /// The next run started on this thread waits for its cancel before it does anything.
    pub static HOLD_UNTIL_CANCELLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Starts the run on its own thread; `events` hears its phases and then exactly one `Finished`.
pub fn start(
    request: Request,
    models: Models,
    supervisor: Supervisor,
    events: impl Fn(Event) + Send + 'static,
) -> Handle {
    let handle = Handle {
        cancel: Cancel::default(),
        job: jobs::Stop::default(),
    };
    let run = handle.clone();
    #[cfg(test)]
    let held = HOLD_UNTIL_CANCELLED.take();
    thread::spawn(move || {
        #[cfg(test)]
        while held && !run.cancelled() {
            thread::sleep(std::time::Duration::from_millis(1));
        }
        let finish = recognize(&request, &models, &supervisor, &run, &events);
        let finish = if run.cancelled() {
            Finish::Cancelled
        } else {
            finish
        };
        events(Event::Finished(finish));
    });
    handle
}

/// An engine refusal or crash, as the reader sees it: its code and message, never a path.
fn engine_outline(error: Option<engine::Error>) -> Outline {
    Outline {
        errors: error
            .map(|error| format!("{}: {}", error.code, error.message))
            .into_iter()
            .collect(),
        ..Outline::default()
    }
}

fn failed(code: &str, outline: Outline) -> Finish {
    Finish::Failed {
        code: code.to_owned(),
        outline,
    }
}

/// One engine run through the supervisor; progress goes to `progress`.
fn engine_run(
    supervisor: &Supervisor,
    handle: &Handle,
    spec: Spec,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Option<jobs::Output>, Value), Option<engine::Error>> {
    supervisor.run(spec, &handle.job, progress)
}

fn recognize(
    request: &Request,
    models: &Models,
    supervisor: &Supervisor,
    handle: &Handle,
    events: &dyn Fn(Event),
) -> Finish {
    let Request {
        input,
        pages,
        settings,
        owner,
    } = request;
    events(Event::Phase(Phase::Preparing));
    let preflight = engine_run(
        supervisor,
        handle,
        Spec {
            owner: *owner,
            job: engine_options(pages, settings, &[], true),
            inputs: vec![input.clone()],
            resumable: false,
        },
        &mut |_, _| {},
    );
    let report = match preflight {
        Ok((_, report)) => report,
        Err(_) if handle.cancelled() => return Finish::Cancelled,
        Err(error) => return failed("start", engine_outline(error)),
    };
    let outline = Outline::from_report(&report);
    match report["outcome"].as_str() {
        Some("no-pages-to-process") => return Finish::NothingToDo(outline),
        Some("no-text-recognized") => return failed("no-text", outline),
        Some("failed") => return failed("failed", outline),
        Some("selected") => {}
        _ => return failed("protocol", outline),
    }
    let mut requested = report["requestedPages"]
        .as_u64()
        .map_or(pages.count(), |n| n as u32);
    if requested == 0 {
        requested = pages.count();
    }
    // `filterValidOcrModelCodes` then the sub-languages each loads.
    let listed = |key: &str| -> Vec<&'static str> {
        let mut codes = Vec::new();
        for code in report[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(model) = registry::model(code)
                && !codes.contains(&model.code)
            {
                codes.push(model.code);
            }
        }
        codes
    };
    let required = registry::with_sublanguages(listed("neededModels"));
    let optional: Vec<_> = listed("optionalModels")
        .into_iter()
        .filter(|code| !required.contains(code))
        .collect();
    drill::delay_at("ocr-model-load");
    if handle.cancelled() {
        return Finish::Cancelled;
    }
    if !required.is_empty() {
        events(Event::Phase(Phase::Models(None)));
        if let Err(error) = models.ensure(&required, &handle.cancel, &mut |progress| {
            events(Event::Phase(Phase::Models(Some(progress.clone()))))
        }) {
            return if error.cancelled() || handle.cancelled() {
                Finish::Cancelled
            } else {
                failed(&format!("model:{}:{}", error.model, error.code), outline)
            };
        }
    }
    // Early-print models are best effort: a run continues without one that cannot be had.
    let mut ready = Vec::new();
    for code in optional {
        match models.ensure(&[code], &handle.cancel, &mut |progress| {
            events(Event::Phase(Phase::Models(Some(progress.clone()))))
        }) {
            Ok(()) => ready.push(code),
            Err(_) if handle.cancelled() => return Finish::Cancelled,
            Err(_) => {}
        }
    }
    if handle.cancelled() {
        return Finish::Cancelled;
    }
    let all: Vec<&str> = required.iter().chain(&ready).copied().collect();
    let mut inputs = vec![input.clone()];
    inputs.extend(all.iter().map(|code| models.path(code)));
    events(Event::Phase(Phase::Processing {
        done: 0,
        total: requested,
    }));
    let run = engine_run(
        supervisor,
        handle,
        Spec {
            owner: *owner,
            job: engine_options(pages, settings, &all, false),
            inputs,
            resumable: true,
        },
        &mut |completed, total| {
            let total = if total > 0 { total } else { requested };
            events(Event::Phase(Phase::Processing {
                done: completed.min(total),
                total,
            }))
        },
    );
    let (output, report) = match run {
        Ok(result) => result,
        Err(_) if handle.cancelled() => return Finish::Cancelled,
        Err(error) => return failed("engine", engine_outline(error)),
    };
    let outline = Outline::from_report(&report);
    match report["outcome"].as_str() {
        Some("written") => {}
        Some("no-pages-to-process") => return Finish::NothingToDo(outline),
        Some("no-text-recognized") => return failed("no-text", outline),
        Some("failed") => return failed("failed", outline),
        _ => return failed("protocol", outline),
    }
    let Some(output) = output else {
        return failed("protocol", outline);
    };
    events(Event::Phase(Phase::Validating));
    drill::delay_at("ocr-validation");
    match validate(input, &output.path, &report, handle) {
        Validation::Cancelled => Finish::Cancelled,
        _ if handle.cancelled() => Finish::Cancelled,
        Validation::Valid => Finish::Written(Candidate { output }, outline),
        Validation::Failed(failure) => validation_failed(outline, failure),
    }
}

fn validation_failed(mut outline: Outline, failure: ValidationFailure) -> Finish {
    outline.validation_failure = Some(failure);
    failed("invalid-result", outline)
}

#[derive(Debug, PartialEq)]
enum Validation {
    Valid,
    Cancelled,
    Failed(ValidationFailure),
}

/// The candidate is the engine's whole report: the digest it names, and the source's pages, each
/// with its own size and rotation, read back by a separate engine call.
fn validate(source: &Path, candidate: &Path, report: &Value, handle: &Handle) -> Validation {
    let digest = match super::models::hash_file(candidate, &|| handle.cancelled()) {
        Ok(Some(digest)) => digest,
        Ok(None) => return Validation::Cancelled,
        Err(error) => {
            return Validation::Failed(ValidationFailure::HashReadFailed { kind: error.kind() });
        }
    };
    if let Some(named) = report["resultSha256"].as_str()
        && named != digest
    {
        return Validation::Failed(ValidationFailure::DigestMismatch);
    }
    let before = match engine::read_page_sizes_cancellable(source, &|| handle.cancelled()) {
        Ok(sizes) => sizes,
        Err(_) if handle.cancelled() => return Validation::Cancelled,
        Err(error) => {
            return Validation::Failed(ValidationFailure::SourcePageSizesFailed {
                code: error.code,
                message: error.message,
            });
        }
    };
    if handle.cancelled() {
        return Validation::Cancelled;
    }
    let after = match engine::read_page_sizes_cancellable(candidate, &|| handle.cancelled()) {
        Ok(sizes) => sizes,
        Err(_) if handle.cancelled() => return Validation::Cancelled,
        Err(error) => {
            return Validation::Failed(ValidationFailure::OutputPageSizesFailed {
                code: error.code,
                message: error.message,
            });
        }
    };
    if before.page_count != after.page_count {
        return Validation::Failed(ValidationFailure::PageCountMismatch {
            expected: before.page_count,
            actual: after.page_count,
        });
    }
    if before.pages.len() != after.pages.len() {
        return Validation::Failed(ValidationFailure::PageCountMismatch {
            expected: before.pages.len() as u32,
            actual: after.pages.len() as u32,
        });
    }
    if let Some((index, (expected, actual))) = before
        .pages
        .iter()
        .zip(&after.pages)
        .enumerate()
        .find(|(_, (expected, actual))| expected != actual)
    {
        let page = expected.page_number.max((index + 1) as u32);
        let failure = if expected.rotation != actual.rotation {
            ValidationFailure::PageRotationChanged {
                page,
                expected: expected.rotation,
                actual: actual.rotation,
            }
        } else if expected.width_points != actual.width_points
            || expected.height_points != actual.height_points
        {
            ValidationFailure::PageSizeChanged {
                page,
                expected_width: expected.width_points,
                expected_height: expected.height_points,
                actual_width: actual.width_points,
                actual_height: actual.height_points,
            }
        } else if expected.x_points != actual.x_points || expected.y_points != actual.y_points {
            ValidationFailure::PageOriginChanged {
                page,
                expected_x: expected.x_points,
                expected_y: expected.y_points,
                actual_x: actual.x_points,
                actual_y: actual.y_points,
            }
        } else if expected.user_unit != actual.user_unit {
            ValidationFailure::PageUserUnitChanged {
                page,
                expected: expected.user_unit,
                actual: actual.user_unit,
            }
        } else {
            ValidationFailure::PageGeometryChanged { page }
        };
        return Validation::Failed(failure);
    }
    Validation::Valid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::chooser::{PageRange, Quality, Segmentation};

    /// The options Electron's `buildEngineOcrOptions` and `buildSearchablePdfOptions` send for the
    /// same dialog state, field for field.
    #[test]
    fn engine_options_match_electron() {
        let settings = Settings::default();
        assert_eq!(
            engine_options(
                &Pages::All { count: 12 },
                &settings,
                &["eng", "ita_old"],
                false
            ),
            json!({"kind": "ocr", "options": {
                "pages": {"kind": "all", "pageCount": 12, "languages": ["eng"]},
                "models": ["eng", "ita_old"], "qualityProfile": "balanced",
                "preprocessingMode": "off", "supersessionPolicy": "replace-all",
                "replaceAllAcknowledged": true,
            }})
        );
        let mut settings = Settings::default();
        settings.toggle("syr");
        settings.promote("syr");
        settings.policy = Policy::MissingOnly;
        settings.segmentation = Segmentation::SparseText;
        settings.set_quality(Quality::PoorScan);
        settings.page_range = PageRange::Current;
        let pages = settings.pages(3, 10).unwrap();
        assert_eq!(
            engine_options(&pages, &settings, &[], true),
            json!({"kind": "ocr", "options": {
                "pages": {"kind": "pages", "pages": [{"pageNumber": 3, "languages": ["syr", "eng"]}]},
                "models": [], "qualityProfile": "poor-scan", "preprocessingMode": "clean",
                "supersessionPolicy": "missing-only", "pageSegmentationMode": 11, "selectOnly": true,
            }})
        );
    }

    #[test]
    fn large_selections_stay_ranges() {
        let settings = Settings::default();
        let one = engine_options(&Pages::Ranges(vec![(1, 6000)]), &settings, &[], false);
        assert_eq!(
            one["options"]["pages"],
            json!({"kind": "range", "firstPage": 1, "lastPage": 6000, "languages": ["eng"]})
        );
        let two = engine_options(
            &Pages::Ranges(vec![(1, 3000), (4000, 7000)]),
            &settings,
            &[],
            false,
        );
        assert_eq!(
            two["options"]["pages"],
            json!({"kind": "ranges", "ranges": [{"firstPage": 1, "lastPage": 3000},
                {"firstPage": 4000, "lastPage": 7000}], "languages": ["eng"]})
        );
        let small = engine_options(&Pages::Ranges(vec![(2, 3), (7, 7)]), &settings, &[], false);
        let listed: Vec<_> = small["options"]["pages"]["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| page["pageNumber"].as_u64().unwrap())
            .collect();
        assert_eq!(listed, [2, 3, 7]);
    }

    #[test]
    fn outlines_read_the_engine_report() {
        let outline = Outline::from_report(&json!({
            "errors": ["page 2 failed"], "omittedCount": 3,
            "diagnostics": [
                {"code": "OCR_EXISTING_TEXT_SKIPPED", "severity": "info", "message": "", "pageNumber": 1},
                {"code": "OCR_NO_TEXT_RECOGNIZED", "severity": "warning", "message": "", "pageNumber": 4},
            ],
        }));
        assert_eq!(outline.kept_pages(), 1);
        assert_eq!(outline.omitted, 3);
        assert_eq!(
            outline.warnings(true).count(),
            0,
            "a blank page after a written run is no warning"
        );
        assert_eq!(outline.warnings(false).count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn ocr_p10_stopping_during_geometry_does_not_read_the_candidate() {
        use std::{
            env, fs,
            os::unix::fs::PermissionsExt,
            process::Command,
            time::{Duration, Instant},
        };
        const CHILD: &str = "EVB_TEST_OCR_STOP_SOURCE_GEOMETRY";
        if let Some(dir) = env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            let handle = Handle {
                cancel: Cancel::default(),
                job: jobs::Stop::default(),
            };
            let other = handle.clone();
            let signal = dir.join("started");
            let release = dir.join("release");
            let driver = thread::spawn(move || {
                let start = Instant::now();
                while !signal.exists() {
                    assert!(
                        start.elapsed() < Duration::from_secs(5),
                        "source size read did not begin"
                    );
                    thread::sleep(Duration::from_millis(2));
                }
                other.cancel();
                fs::write(release, []).unwrap();
            });
            let input = dir.join("input.pdf");
            fs::write(&input, b"%PDF-1.4\n%%EOF\n").unwrap();
            let _ = validate(&input, &input, &json!({}), &handle);
            driver.join().unwrap();
            assert_eq!(
                fs::read_to_string(dir.join("calls"))
                    .unwrap()
                    .lines()
                    .count(),
                1,
                "Stop must not launch a second page-size read"
            );
            let uninterrupted = Handle {
                cancel: Cancel::default(),
                job: jobs::Stop::default(),
            };
            assert_eq!(
                validate(&input, &input, &json!({}), &uninterrupted),
                Validation::Valid
            );
            assert_eq!(
                fs::read_to_string(dir.join("calls"))
                    .unwrap()
                    .lines()
                    .count(),
                3
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let runner = dir.path().join("ocr-check-test");
        let me = env::current_exe().unwrap();
        if fs::hard_link(&me, &runner).is_err() {
            fs::copy(me, &runner).unwrap();
        }
        let helper = dir.path().join("evb-engine");
        fs::write(&helper,r#"#!/usr/bin/env python3
import json, sys, time
from pathlib import Path
json.load(sys.stdin)
d=Path(__file__).parent
with (d/"calls").open("a") as f: f.write("geometry\n")
(d/"started").touch()
for i in range(2500):
    if (d/"release").exists(): break
    time.sleep(.002)
print(json.dumps({"type":"result","result":{"report":{"data":{"pageCount":1,"pages":[{"pageNumber":1,"xPoints":0,"yPoints":0,"widthPoints":500,"heightPoints":700,"rotation":0,"userUnit":1}]}}}}))
"#).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(runner)
            .args([
                "--exact",
                "ocr::run::tests::ocr_p10_stopping_during_geometry_does_not_read_the_candidate",
                // Lets the copy find the stand-in engine beside it.
                "--include-ignored",
                "--nocapture",
            ])
            .env(CHILD, dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn validation_failure_renders_localized_notice_in_every_language() {
        use crate::{
            ocr::session,
            shell::catalog::{LANGUAGES, Strings, language},
        };
        let secret_path = "/private/path/secret-doc.pdf";
        let failures = [
            ValidationFailure::HashReadFailed {
                kind: std::io::ErrorKind::NotFound,
            },
            ValidationFailure::DigestMismatch,
            ValidationFailure::SourcePageSizesFailed {
                code: "damaged".into(),
                message: format!("corrupt source xref at {secret_path}"),
            },
            ValidationFailure::OutputPageSizesFailed {
                code: "damaged".into(),
                message: format!("corrupt candidate xref at {secret_path}"),
            },
            ValidationFailure::PageCountMismatch {
                expected: 1_234,
                actual: 12,
            },
            ValidationFailure::PageRotationChanged {
                page: 3,
                expected: 0,
                actual: 90,
            },
            ValidationFailure::PageSizeChanged {
                page: 2,
                expected_width: 595.5,
                expected_height: 842.0,
                actual_width: 600.0,
                actual_height: 800.5,
            },
            ValidationFailure::PageOriginChanged {
                page: 4,
                expected_x: 0.0,
                expected_y: 12.5,
                actual_x: 5.5,
                actual_y: 12.5,
            },
            ValidationFailure::PageUserUnitChanged {
                page: 5,
                expected: 1.0,
                actual: 1.5,
            },
            ValidationFailure::PageGeometryChanged { page: 6 },
        ];
        let en = Strings::new(language("en"));
        for failure in &failures {
            let Finish::Failed { code, outline } =
                validation_failed(Outline::default(), failure.clone())
            else {
                panic!("expected Finish::Failed");
            };
            assert_eq!(code, "invalid-result");
            assert!(
                outline.errors.is_empty(),
                "typed validation failures must not push raw prose into outline.errors"
            );
            let outcome = session::Outcome::Failed { code, outline };
            let (_, en_warn, en_lines) = session::outcome(&outcome, &en);
            assert!(en_warn);
            assert_eq!(en_lines.len(), 1);
            for (index, (locale, _)) in LANGUAGES.iter().enumerate() {
                let strings = Strings::new(index);
                let (title, warn, lines) = session::outcome(&outcome, &strings);
                assert!(warn, "{locale}");
                assert_eq!(lines.len(), 1, "{locale}: {lines:?}");
                let visible = &lines[0];
                assert!(
                    !visible.trim().is_empty() && !visible.starts_with("errors.ocr."),
                    "{locale}: missing catalogue entry: {visible:?}"
                );
                assert!(
                    !visible.contains('{') && !visible.contains('}'),
                    "{locale}: unexpanded placeholder in {visible:?}"
                );
                assert!(
                    !visible.contains(secret_path)
                        && !visible.contains("corrupt source xref")
                        && !visible.contains("corrupt candidate xref")
                        && !visible.contains("damaged"),
                    "{locale}: technical detail leaked into visible notice: {visible:?}"
                );
                assert!(!title.trim().is_empty(), "{locale}");
                if *locale != "en" {
                    assert_ne!(
                        visible, &en_lines[0],
                        "{locale}: visible validation notice stayed in English: {visible:?}"
                    );
                }
            }
        }
        // Check German number and unit formatting explicitly.
        let de = Strings::new(language("de"));
        let Finish::Failed { code, outline } = validation_failed(
            Outline::default(),
            ValidationFailure::PageSizeChanged {
                page: 2,
                expected_width: 595.5,
                expected_height: 842.0,
                actual_width: 600.0,
                actual_height: 800.5,
            },
        ) else {
            panic!("expected Finish::Failed");
        };
        let (title, warn, lines) =
            session::outcome(&session::Outcome::Failed { code, outline }, &de);
        assert!(warn);
        assert_eq!(title, "Durchsuchbares PDF konnte nicht erstellt werden");
        assert_eq!(
            lines,
            vec![
                "Die Größe von Seite 2 hat sich in der OCR-Ausgabe von 595,5 × 842 pt auf 600 × 800,5 pt geändert."
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn validation_failure_names_reason_in_outline_and_outcome() {
        use crate::{
            ocr::session,
            shell::catalog::{Strings, language},
        };
        use std::{env, fs, os::unix::fs::PermissionsExt, process::Command};

        const CHILD: &str = "EVB_TEST_OCR_VALIDATE_REASON";
        if let Some(dir) = env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            let dir_str = dir.to_string_lossy().into_owned();
            let handle = Handle {
                cancel: Cancel::default(),
                job: jobs::Stop::default(),
            };
            let source = dir.join("source.pdf");
            let candidate = dir.join("candidate.pdf");
            fs::write(&source, b"%PDF-1.4\n%%EOF\n").unwrap();
            fs::write(&candidate, b"%PDF-1.4\n%ocr\n%%EOF\n").unwrap();
            let en = Strings::new(language("en"));
            let de = Strings::new(language("de"));

            let check_failure =
                |result: Validation, expected_en: &str, expected_de: &str, expected_log: &str| {
                    let Validation::Failed(failure) = result else {
                        panic!("expected Validation::Failed, got {result:?}");
                    };
                    let Finish::Failed { code, outline } =
                        validation_failed(Outline::default(), failure.clone())
                    else {
                        panic!("expected Finish::Failed");
                    };
                    assert_eq!(code, "invalid-result");
                    assert!(outline.errors.is_empty());
                    assert_eq!(outline.validation_failure.as_ref(), Some(&failure));
                    let details = outline.diagnostic_details();
                    assert!(
                        details.iter().any(|line| line.contains(expected_log)),
                        "log details missing {expected_log:?}: {details:?}"
                    );
                    let outcome = session::Outcome::Failed { code, outline };
                    let (_, en_warn, en_lines) = session::outcome(&outcome, &en);
                    let (_, de_warn, de_lines) = session::outcome(&outcome, &de);
                    assert!(en_warn && de_warn);
                    assert!(
                        en_lines.iter().any(|line| line.contains(expected_en)),
                        "English lines missing {expected_en:?}: {en_lines:?}"
                    );
                    assert!(
                        de_lines.iter().any(|line| line.contains(expected_de)),
                        "German lines missing {expected_de:?}: {de_lines:?}"
                    );
                    assert_ne!(en_lines, de_lines, "visible notice must localize");
                    for line in en_lines.iter().chain(&de_lines) {
                        assert!(
                            !line.contains(&dir_str),
                            "visible notice leaked file path: {line:?}"
                        );
                        assert!(
                            !line.contains("corrupt source xref")
                                && !line.contains("corrupt candidate xref"),
                            "visible notice leaked raw engine error text: {line:?}"
                        );
                    }
                };

            // 1. Missing candidate file fails hash check; I/O kind goes to log only.
            let missing = dir.join("missing.pdf");
            check_failure(
                validate(&source, &missing, &json!({}), &handle),
                "Could not read the OCR output file",
                "OCR-Ausgabedatei konnte zur Überprüfung nicht gelesen werden",
                "could not hash OCR output",
            );

            // 2. Digest mismatch.
            check_failure(
                validate(
                    &source,
                    &candidate,
                    &json!({"resultSha256": "0000000000000000"}),
                    &handle,
                ),
                "did not pass verification",
                "Überprüfung nicht bestanden",
                "digest did not match",
            );

            // 3. Source page-size read failure: path-bearing engine message stays in log only.
            fs::write(dir.join("mode"), "source-fail").unwrap();
            check_failure(
                validate(&source, &candidate, &json!({}), &handle),
                "original document",
                "Originaldokuments",
                "could not read source page sizes: damaged: corrupt source xref",
            );

            // 4. Candidate page-size read failure: path-bearing engine message stays in log only.
            fs::write(dir.join("mode"), "candidate-fail").unwrap();
            check_failure(
                validate(&source, &candidate, &json!({}), &handle),
                "from the OCR output",
                "Seitengrößen der OCR-Ausgabe",
                "could not read OCR output page sizes: damaged: corrupt candidate xref",
            );

            // 5. Page count mismatch.
            fs::write(dir.join("mode"), "count-mismatch").unwrap();
            check_failure(
                validate(&source, &candidate, &json!({}), &handle),
                "page count (1) did not match the original document (2)",
                "Seitenanzahl der OCR-Ausgabe (1) stimmt nicht mit dem Originaldokument (2)",
                "page count (1) did not match source (2)",
            );

            // 6. Rotation mismatch on page 1.
            fs::write(dir.join("mode"), "rotation-mismatch").unwrap();
            check_failure(
                validate(&source, &candidate, &json!({}), &handle),
                "Page 1 rotation changed from 0° to 90°",
                "Drehung von Seite 1 hat sich in der OCR-Ausgabe von 0° auf 90° geändert",
                "page 1 rotation changed from 0 to 90",
            );

            // 7. Page size mismatch with fractional dimensions (locale decimal separator).
            fs::write(dir.join("mode"), "size-mismatch").unwrap();
            check_failure(
                validate(&source, &candidate, &json!({}), &handle),
                "Page 1 size changed from 500.5 × 700 pt to 600 × 700.5 pt",
                "Größe von Seite 1 hat sich in der OCR-Ausgabe von 500,5 × 700 pt auf 600 × 700,5 pt geändert",
                "page 1 size changed from 500.5x700.0 to 600.0x700.5",
            );
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let runner = dir.path().join("ocr-validate-reason-test");
        let me = env::current_exe().unwrap();
        if fs::hard_link(&me, &runner).is_err() {
            fs::copy(me, &runner).unwrap();
        }
        let helper = dir.path().join("evb-engine");
        fs::write(
            &helper,
            r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
req = json.load(sys.stdin)
d = Path(__file__).parent
mode = (d / "mode").read_text().strip()
raw_path = req["inputs"][0]
inp = Path(raw_path).name
def page(n, rot=0, w=500, h=700):
    return {"pageNumber": n, "xPoints": 0, "yPoints": 0, "widthPoints": w, "heightPoints": h, "rotation": rot, "userUnit": 1}
if mode == "source-fail" and inp == "source.pdf":
    print(json.dumps({"type": "error", "code": "damaged", "message": f"corrupt source xref at {raw_path}"}))
elif mode == "candidate-fail" and inp == "candidate.pdf":
    print(json.dumps({"type": "error", "code": "damaged", "message": f"corrupt candidate xref at {raw_path}"}))
elif mode == "count-mismatch":
    pages = [page(1), page(2)] if inp == "source.pdf" else [page(1)]
    print(json.dumps({"type": "result", "result": {"report": {"data": {"pageCount": len(pages), "pages": pages}}}}))
elif mode == "rotation-mismatch":
    rot = 0 if inp == "source.pdf" else 90
    print(json.dumps({"type": "result", "result": {"report": {"data": {"pageCount": 1, "pages": [page(1, rot)]}}}}))
elif mode == "size-mismatch":
    p = page(1, w=500.5, h=700.0) if inp == "source.pdf" else page(1, w=600.0, h=700.5)
    print(json.dumps({"type": "result", "result": {"report": {"data": {"pageCount": 1, "pages": [p]}}}}))
else:
    print(json.dumps({"type": "result", "result": {"report": {"data": {"pageCount": 1, "pages": [page(1)]}}}}))
"#,
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(runner)
            .args([
                "--exact",
                "ocr::run::tests::validation_failure_names_reason_in_outline_and_outcome",
                "--include-ignored",
                "--nocapture",
            ])
            .env(CHILD, dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "status={:?}\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}
