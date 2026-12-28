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
use std::{collections::BTreeSet, path::Path, thread};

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
    FinishPicture,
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

/// What the engine reported beside its outcome.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    pub pages: Vec<(u32, String)>,
    pub errors: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub omitted: u32,
    /// Pages where OCR found no text, counted by the engine apart from the capped notice list.
    pub no_text_count: u32,
    /// Pages that kept existing text, counted by the engine apart from the capped notice list.
    pub kept_count: u32,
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
            pages: serde_json::from_value(report["pageOutcomes"].clone()).unwrap_or_default(),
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
            no_text_count: report["noTextPages"].as_u64().unwrap_or(0) as u32,
            kept_count: report["keptPages"].as_u64().unwrap_or(0) as u32,
        }
    }

    /// `countKeptExistingTextPages`, using the engine's uncapped count when present.
    pub fn kept_pages(&self) -> usize {
        self.kept().count().max(self.kept_count as usize)
    }

    pub fn count(&self, state: &str) -> usize {
        self.pages
            .iter()
            .filter(|(_, value)| value == state)
            .count()
    }

    fn accounts_for(&self, pages: &Pages, report: &Value) -> bool {
        self.pages.iter().map(|(page, _)| *page).eq(pages.numbers())
            && self.pages.iter().all(|(_, state)| {
                matches!(
                    state.as_str(),
                    "added" | "kept" | "empty" | "unreadable" | "untouched"
                )
            })
            && self.count("added") > 0
            && report["recognizedPages"].as_u64() == Some(self.count("added") as u64)
            && self.count("kept") == self.kept_count as usize
            && self.count("empty") == self.no_text_count as usize
    }

    /// Only pages proven to have text can close the cleanup offer.
    pub fn pages_with_text(&self) -> impl Iterator<Item = u32> {
        self.pages
            .iter()
            .filter_map(|(page, state)| matches!(state.as_str(), "added" | "kept").then_some(*page))
    }

    fn kept(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.info && d.code == "OCR_EXISTING_TEXT_SKIPPED")
    }

    /// Non-info diagnostics reported by the engine, including pages where OCR found no text.
    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| !d.info)
    }

    /// Sorted, deduplicated 1-based page numbers where OCR found no text.
    pub fn no_text_pages(&self) -> Vec<u32> {
        self.no_text_page_set().into_iter().collect()
    }

    /// 1-based page numbers where OCR found no text.
    pub fn no_text_page_set(&self) -> BTreeSet<u32> {
        if !self.pages.is_empty() {
            return self
                .pages
                .iter()
                .filter_map(|(n, state)| (state == "empty").then_some(*n))
                .collect();
        }
        self.diagnostics
            .iter()
            .filter(|d| d.code == "OCR_NO_TEXT_RECOGNIZED")
            .filter_map(|d| d.page.filter(|&page| page > 0))
            .collect()
    }

    /// Whether an `OCR_NO_TEXT_RECOGNIZED` diagnostic lacked a valid page number.
    pub fn has_unpaged_no_text(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.code == "OCR_NO_TEXT_RECOGNIZED" && !d.page.is_some_and(|p| p > 0))
    }

    /// Total pages where OCR found no text, using the engine's uncapped count when present.
    pub fn no_text_total(&self) -> usize {
        self.no_text_page_set()
            .len()
            .max(self.no_text_count as usize)
            .max(usize::from(self.has_unpaged_no_text()))
    }

    #[cfg(test)]
    /// Whether any page without recognized text is missing its page number (either unpaged or
    /// omitted from the capped `diagnostics` list).
    pub fn has_unlisted_no_text(&self) -> bool {
        self.has_unpaged_no_text() || self.no_text_count as usize > self.no_text_page_set().len()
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
    pub basis: std::sync::Arc<crate::pilot_edit::OcrBasis>,
    pub pages: Pages,
    pub settings: Settings,
    pub owner: jobs::OwnerId,
}

/// A running OCR. Dropping it does not stop the run; `cancel` does.
#[derive(Clone, Default)]
pub struct Handle {
    cancel: Cancel,
    pub(super) job: jobs::Stop,
    pub(super) recognized: std::sync::Arc<std::sync::atomic::AtomicU32>,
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
    /// The next run started on this thread finishes immediately with this candidate.
    pub static NEXT_WRITTEN: std::cell::RefCell<Option<(Candidate, Outline)>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    static RECOVERING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The process hook runs before unwinding. Only this worker has a catcher
/// that can turn a panic into a terminal OCR result.
pub(crate) fn can_unwind() -> bool {
    RECOVERING.try_with(|flag| flag.get()).unwrap_or(false)
}

/// Starts the run on its own thread; `events` hears its phases and then exactly one `Finished`.
pub fn start(
    request: Request,
    models: Models,
    supervisor: Supervisor,
    events: impl Fn(Event) + Send + 'static,
) -> std::io::Result<Handle> {
    let handle = Handle {
        job: request.basis.stop.clone(),
        ..Handle::default()
    };
    let run = handle.clone();
    #[cfg(test)]
    let held = HOLD_UNTIL_CANCELLED.take();
    #[cfg(test)]
    if let Some((candidate, outline)) = NEXT_WRITTEN.with(|slot| slot.borrow_mut().take()) {
        // Deliver the scripted reply before GPUI polls the receiver.
        events(Event::Finished(Finish::Written(candidate, outline)));
        return Ok(handle);
    }
    thread::Builder::new()
        .name("evb-ocr".into())
        .spawn(move || {
            #[cfg(test)]
            while held && !run.cancelled() {
                thread::sleep(std::time::Duration::from_millis(1));
            }
            RECOVERING.set(true);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recognize(&request, &models, &supervisor, &run, &events)
            }));
            RECOVERING.set(false);
            let finish = outcome.unwrap_or_else(|_| failed("worker-crashed", Outline::default()));
            let finish = if run.cancelled() {
                Finish::Cancelled
            } else {
                finish
            };
            events(Event::Finished(finish));
        })?;
    Ok(handle)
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
        basis,
        pages,
        settings,
        owner,
    } = request;
    events(Event::Phase(Phase::Preparing));
    let input = match basis.pin(|| !handle.cancelled()) {
        Ok(input) => input,
        Err(_) if handle.cancelled() => return Finish::Cancelled,
        Err(error) => return failed("start", engine_outline(Some(error))),
    };
    let preflight = engine_run(
        supervisor,
        handle,
        Spec {
            owner: *owner,
            job: engine_options(pages, settings, &[], true),
            inputs: vec![input.clone()],
            storage: crate::jobs::Storage::Scratch,
        },
        &mut |_, _| {},
    );
    let report = match preflight {
        Ok((_, report)) => report,
        Err(_) if handle.cancelled() => return Finish::Cancelled,
        Err(Some(error)) if crate::pilot_edit::is_full_disk(&error.message) => {
            return failed("disk-full", engine_outline(Some(error)));
        }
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
    let run = supervisor.run_with_progress(
        Spec {
            owner: *owner,
            job: engine_options(pages, settings, &all, false),
            inputs,
            storage: crate::jobs::Storage::Resume,
        },
        &handle.job,
        &mut |progress| {
            if progress.phase.as_deref() == Some("ocr-words") {
                handle
                    .recognized
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let (completed, total) = (progress.completed, progress.total);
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
        Err(Some(error)) if crate::pilot_edit::is_full_disk(&error.message) => {
            return failed("disk-full", engine_outline(Some(error)));
        }
        Err(error) => return failed("engine", engine_outline(error)),
    };
    let outline = Outline::from_report(&report);
    match report["outcome"].as_str() {
        Some("written") if outline.accounts_for(pages, &report) => {}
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
        Some(()) if !handle.cancelled() => Finish::Written(Candidate { output }, outline),
        _ if handle.cancelled() => Finish::Cancelled,
        _ => {
            output.preserve_checkpoints();
            failed("invalid-result", outline)
        }
    }
}

/// The candidate is the engine's whole report: the digest it names, and the source's pages, each
/// with its own size and rotation, read back by a separate engine call.
fn validate(source: &Path, candidate: &Path, report: &Value, handle: &Handle) -> Option<()> {
    let digest = super::models::hash(candidate, &|| handle.cancelled())?;
    if let Some(named) = report["resultSha256"].as_str()
        && named != digest
    {
        return None;
    }
    let before = engine::read_page_sizes_cancellable(source, &|| handle.cancelled()).ok()?;
    if handle.cancelled() {
        return None;
    }
    let after = engine::read_page_sizes_cancellable(candidate, &|| handle.cancelled()).ok()?;
    (before.page_count == after.page_count && before.pages == after.pages).then_some(())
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
    fn only_exact_page_results_can_reach_adoption() {
        let selected = Pages::All { count: 5 };
        let mut report = json!({"recognizedPages":1,"keptPages":1,"noTextPages":1,
            "pageOutcomes":[[1,"untouched"],[2,"added"],[3,"empty"],[4,"kept"],[5,"unreadable"]]});
        let outline = Outline::from_report(&report);
        assert!(outline.accounts_for(&selected, &report));
        assert_eq!(outline.pages_with_text().collect::<Vec<_>>(), [2, 4]);
        assert_eq!(outline.no_text_pages(), [3]);
        for invalid in [
            json!([2, "untouched"]),
            json!([6, "added"]),
            json!([1, "added"]),
            json!([1, "unknown"]),
        ] {
            report["pageOutcomes"][0] = invalid;
            assert!(!Outline::from_report(&report).accounts_for(&selected, &report));
        }
    }

    #[test]
    fn outlines_read_the_engine_report() {
        let outline = Outline::from_report(&json!({
            "errors": ["page 2 failed"], "omittedCount": 3,
            "noTextPages": 4, "keptPages": 10002,
            "diagnostics": [
                {"code": "OCR_EXISTING_TEXT_SKIPPED", "severity": "info", "message": "", "pageNumber": 1},
                {"code": "OCR_NO_TEXT_RECOGNIZED", "severity": "warning", "message": "", "pageNumber": 4},
            ],
        }));
        assert_eq!(outline.kept_pages(), 10002);
        assert_eq!(outline.omitted, 3);
        assert_eq!(outline.warnings().count(), 1);
        assert_eq!(outline.no_text_pages(), vec![4]);
        assert_eq!(outline.no_text_total(), 4);
        assert!(!outline.has_unpaged_no_text());
        assert!(outline.has_unlisted_no_text());
    }

    #[cfg(unix)]
    #[test]
    fn ocr_p10_stopping_during_geometry_does_not_read_the_candidate() {
        use std::{
            env, fs,
            process::Command,
            time::{Duration, Instant},
        };
        const CHILD: &str = "EVB_TEST_OCR_STOP_SOURCE_GEOMETRY";
        if let Some(dir) = env::var_os(CHILD) {
            let dir = std::path::PathBuf::from(dir);
            let handle = Handle::default();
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
            let uninterrupted = Handle::default();
            assert!(validate(&input, &input, &json!({}), &uninterrupted).is_some());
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
        crate::test_exec::copy_executable(&me, &runner);
        let helper = dir.path().join("evb-engine");
        crate::test_exec::write_script(
            &helper,
            r#"#!/usr/bin/env python3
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
"#,
        );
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
}
