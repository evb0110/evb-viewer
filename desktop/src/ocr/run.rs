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
    history::pages::{PageMap, Slot},
    jobs::{self, Spec, Supervisor},
    store::drill,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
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
    /// Stopped by the reader: the pages finished until then are added.
    Stopping,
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
    pub errors: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub omitted: u32,
    /// Pages where OCR found no text, counted by the engine apart from the capped notice list.
    pub no_text_count: u32,
    /// Pages that kept existing text, counted by the engine apart from the capped notice list.
    pub kept_count: u32,
    /// Counts from the final write and the original request, even after a stop or page move.
    pub with_text: u32,
    pub total: u32,
    /// Pages left unread when the reader stopped the run.
    pub stopped_before: Option<Vec<u32>>,
    /// The pages it had read, where these are not simply the pages asked for.
    pub read: Option<Vec<u32>>,
    /// Pages read, but turned or cropped before their text was there. They got none.
    pub changed: Vec<u32>,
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
            no_text_count: report["noTextPages"].as_u64().unwrap_or(0) as u32,
            kept_count: report["keptPages"].as_u64().unwrap_or(0) as u32,
            ..Self::default()
        }
    }

    /// `countKeptExistingTextPages`, using the engine's uncapped count when present.
    pub fn kept_pages(&self) -> usize {
        self.kept().count().max(self.kept_count as usize)
    }

    /// The pages that were read and seen to have text of their own.
    pub fn pages_with_text(&self) -> impl Iterator<Item = u32> {
        self.kept().filter_map(|d| d.page)
    }

    /// The listed notices of pages that kept their own text.
    pub fn kept(&self) -> impl Iterator<Item = &Diagnostic> {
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

    /// Whether any page without recognized text is missing its page number (either unpaged or
    /// omitted from the capped `diagnostics` list).
    pub fn has_unlisted_no_text(&self) -> bool {
        self.has_unpaged_no_text() || self.no_text_count as usize > self.no_text_page_set().len()
    }
}

/// A searchable copy the engine wrote and the run checked. Its file lives in job scratch until dropped.
pub struct Candidate {
    pub output: jobs::Output,
    /// The recognized pages it was written from.
    pub pages: Option<Finished>,
}

/// The folder of finished pages, kept for the next run of the same job until the document has them.
pub struct Finished(pub Option<jobs::Output>);

impl Drop for Finished {
    fn drop(&mut self) {
        if let Some(pages) = self.0.take() {
            pages.keep();
        }
    }
}

impl Candidate {
    pub fn path(&self) -> &Path {
        &self.output.path
    }
}

pub enum Finish {
    Written(Box<Candidate>, Outline),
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
    pub(crate) job: jobs::Stop,
    pub(super) recognition: jobs::Stop,
}

impl Handle {
    /// Ends the run without a result. The finished pages stay for the next run of the same job.
    pub fn cancel(&self) {
        self.cancel.cancel();
        self.recognition.interrupt(true);
        self.job.stop();
    }

    /// Ends recognition. The finished pages are still written.
    pub fn finish(&self) {
        self.recognition.stop();
    }

    /// Whether the reader ended it, with or without a result.
    pub fn stopped(&self) -> bool {
        self.cancelled() || self.recognition.stopped()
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
    json!({"kind": if select_only { "ocr" } else { "ocr-pages" }, "options": options})
}

/// The finished pages in the folder of an `ocr-pages` job, by page number. The engine names the
/// folder in there after the whole book. A second one is of another book that shares the slot,
/// and which of them is this one's cannot be told: neither is used.
fn finished_pages(folder: &Path) -> std::io::Result<BTreeMap<u32, PathBuf>> {
    let mut pages = BTreeMap::new();
    let mut books = 0;
    for job in std::fs::read_dir(folder)? {
        let job = job?;
        if !job.file_type()?.is_dir() {
            continue;
        }
        books += 1;
        if books > 1 {
            return Err(std::io::Error::other("Finished pages of two books"));
        }
        for file in std::fs::read_dir(job.path())? {
            let path = file?.path();
            let page = path
                .file_name()
                .and_then(|name| name.to_str()?.strip_prefix("page-")?.strip_suffix(".json"))
                .and_then(|page| page.parse().ok());
            if let Some(page) = page {
                pages.insert(page, path);
            }
        }
    }
    Ok(pages)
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

#[cfg(test)]
pub(crate) struct TestHook(bool, Option<(Candidate, Outline)>);
#[cfg(not(test))]
pub(crate) struct TestHook;

impl TestHook {
    pub(crate) fn take() -> Self {
        #[cfg(test)]
        {
            Self(
                HOLD_UNTIL_CANCELLED.take(),
                NEXT_WRITTEN.with(|slot| slot.borrow_mut().take()),
            )
        }
        #[cfg(not(test))]
        Self
    }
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
        ..Default::default()
    };
    start_with(
        request,
        handle.clone(),
        TestHook::take(),
        models,
        supervisor,
        events,
    )?;
    Ok(handle)
}

pub(crate) fn start_with(
    request: Request,
    run: Handle,
    #[cfg_attr(not(test), allow(unused_variables))] hook: TestHook,
    models: Models,
    supervisor: Supervisor,
    events: impl Fn(Event) + Send + 'static,
) -> std::io::Result<()> {
    #[cfg(test)]
    let TestHook(held, written) = hook;
    #[cfg(test)]
    if let Some((candidate, outline)) = written {
        // Deliver the scripted reply before GPUI polls the receiver.
        events(Event::Finished(Finish::Written(
            Box::new(candidate),
            outline,
        )));
        return Ok(());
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
    Ok(())
}

fn engine_failed(fallback: &str, error: Option<engine::Error>) -> Finish {
    let code = error.as_ref().map(|error| {
        crate::app_log::error(&format!("OCR failed: {error}"));
        crate::shell::catalog::file_code(error)
    });
    failed(
        code.filter(|code| crate::shell::catalog::file_key(code).is_some())
            .unwrap_or(fallback),
        Outline::default(),
    )
}

fn pinned<'a>(
    basis: &'a crate::pilot_edit::OcrBasis,
    handle: &Handle,
) -> Result<&'a PathBuf, Box<Finish>> {
    basis.pin(|| !handle.cancelled()).map_err(|error| {
        Box::new(if handle.cancelled() {
            Finish::Cancelled
        } else {
            engine_failed("start", Some(error))
        })
    })
}

fn failed(code: &str, outline: Outline) -> Finish {
    Finish::Failed {
        code: code.to_owned(),
        outline,
    }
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
    let input = match pinned(basis, handle) {
        Ok(input) => input,
        Err(finish) => return *finish,
    };
    let preflight = supervisor.run(
        Spec {
            owner: *owner,
            job: engine_options(pages, settings, &[], true),
            inputs: vec![input.clone()],
            storage: crate::jobs::Storage::Scratch,
        },
        &handle.job,
        &mut |_, _| {},
    );
    let report = match preflight {
        Ok((_, report)) => report,
        Err(_) if handle.cancelled() => return Finish::Cancelled,
        Err(error) => return engine_failed("start", error),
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
    let run = supervisor.run(
        Spec {
            owner: *owner,
            job: engine_options(pages, settings, &all, false),
            inputs,
            storage: crate::jobs::Storage::Pages,
        },
        &handle.recognition,
        &mut |completed, total| {
            let total = if total > 0 { total } else { requested };
            events(Event::Phase(Phase::Processing {
                done: completed.min(total),
                total,
            }))
        },
    );
    let (pages, report) = match run {
        Ok((Some(pages), report)) => (pages, report),
        Ok((None, _)) => return failed("protocol", outline),
        Err(_) if handle.cancelled() || handle.recognition.stopped() => return Finish::Cancelled,
        Err(error) => return engine_failed("engine", error),
    };
    if handle.cancelled() {
        pages.keep();
        return Finish::Cancelled;
    }
    let stopped = report.is_null();
    let mut outline = if stopped {
        outline
    } else {
        Outline::from_report(&report)
    };
    match report["outcome"].as_str() {
        _ if stopped => {}
        Some("recognized") => {}
        Some("no-pages-to-process") => return Finish::NothingToDo(outline),
        Some("no-text-recognized") => return failed("no-text", outline),
        Some("failed") => return failed("failed", outline),
        _ => return failed("protocol", outline),
    }
    let finished = match finished_pages(&pages.path) {
        Ok(found) => found,
        Err(error) => return engine_failed("engine", Some(error.into())),
    };
    if stopped && finished.is_empty() {
        return Finish::Cancelled;
    }
    let pages = Finished(Some(pages));
    events(Event::Phase(Phase::Validating));
    let read: BTreeSet<u32> = finished.keys().copied().collect();
    let written = write(supervisor, handle, *owner, settings, input, finished);
    let (output, report) = match written {
        Ok(result) => result,
        Err(None) => return Finish::Cancelled,
        Err(error) => return engine_failed("engine", error),
    };
    let Some(output) = output else {
        // The pages read until the stop had no text.
        return if stopped {
            Finish::Cancelled
        } else {
            failed("protocol", outline)
        };
    };
    outline.with_text = report["recognizedPages"].as_u64().unwrap_or(0) as u32;
    outline.total = requested;
    if stopped {
        let added = Outline::from_report(&report);
        outline.diagnostics.extend(added.diagnostics);
        outline.omitted += added.omitted;
        outline.no_text_count = added.no_text_count;
        outline.stopped_before = Some(
            (request.pages.numbers())
                .filter(|page| !read.contains(page))
                .collect(),
        );
        outline.read = Some(read.into_iter().collect());
    }
    drill::delay_at("ocr-validation");
    match validate(input, &output.path, &report, handle) {
        Ok(()) if !handle.cancelled() => Finish::Written(
            Box::new(Candidate {
                output,
                pages: Some(pages),
            }),
            outline,
        ),
        Err(reason) if !handle.cancelled() => failed(reason, outline),
        _ => Finish::Cancelled,
    }
}

/// Puts finished pages, by the page of `input` each belongs to, onto `input`.
fn write(
    supervisor: &Supervisor,
    handle: &Handle,
    owner: jobs::OwnerId,
    settings: &Settings,
    input: &Path,
    finished: BTreeMap<u32, PathBuf>,
) -> Result<(Option<jobs::Output>, Value), Option<engine::Error>> {
    let (pages, files): (Vec<u32>, Vec<PathBuf>) = finished.into_iter().unzip();
    supervisor.run(
        Spec {
            owner,
            job: json!({"kind": "ocr-write", "options": {
                "pages": pages, "supersessionPolicy": settings.policy.id()}}),
            inputs: std::iter::once(input.to_owned()).chain(files).collect(),
            storage: crate::jobs::Storage::Scratch,
        },
        &handle.job,
        &mut |_, _| {},
    )
}

/// Writes the finished pages of `candidate` again, onto the bytes `request` names now. `moved` tells
/// where their pages went. Text of a deleted page is dropped, and a page drawn anew is left out.
/// `Err(None)` when no page is left.
pub fn follow(
    candidate: &mut Candidate,
    outline: &Outline,
    request: &Request,
    moved: &PageMap,
    supervisor: &Supervisor,
    handle: &Handle,
) -> Result<Outline, Option<Box<Finish>>> {
    let input = pinned(&request.basis, handle)?;
    let outline = outline.clone();
    let folder = candidate.pages.as_ref().and_then(|pages| pages.0.as_ref());
    let folder = folder.ok_or(None)?;
    let mut read = finished_pages(&folder.path)
        .map_err(|error| Box::new(engine_failed("engine", Some(error.into()))))?;
    let mut finished = BTreeMap::new();
    let mut now = BTreeMap::new();
    let mut changed = moved.follow(&read.keys().copied().collect());
    changed.retain(|page| moved.redrawn(page - 1));
    for (page, slot) in (1..).zip(moved.slots()) {
        let Slot::From(before) = slot else {
            continue;
        };
        now.insert(before + 1, page);
        if let Some(file) = read.remove(&(before + 1))
            && !changed.contains(&page)
        {
            finished.insert(page, file);
        }
    }
    if finished.is_empty() {
        return Err(None);
    }
    let read = finished.keys().copied().collect();
    let (output, report) = match write(
        supervisor,
        handle,
        request.owner,
        &request.settings,
        input,
        finished,
    ) {
        Ok(written) => written,
        Err(_) if handle.cancelled() => return Err(Some(Box::new(Finish::Cancelled))),
        Err(error) => return Err(Some(Box::new(engine_failed("engine", error)))),
    };
    let output = output.ok_or(None)?;
    if let Err(reason) = validate(input, &output.path, &report, handle) {
        return Err(Some(Box::new(if handle.cancelled() {
            Finish::Cancelled
        } else {
            failed(reason, outline)
        })));
    }
    candidate.output = output;
    let count = |key: &str| report[key].as_u64().unwrap_or(0) as u32;
    Ok(Outline {
        diagnostics: outline
            .diagnostics
            .into_iter()
            .filter_map(|mut notice| {
                if let Some(page) = notice.page.filter(|page| *page > 0) {
                    notice.page = Some(*now.get(&page)?);
                }
                Some(notice)
            })
            .collect(),
        no_text_count: count("noTextPages"),
        with_text: count("recognizedPages"),
        stopped_before: outline.stopped_before.map(|left| {
            (moved.follow(&left.into_iter().collect()))
                .union(&changed)
                .copied()
                .collect()
        }),
        read: Some(read),
        changed: changed.into_iter().collect(),
        ..outline
    })
}

/// The candidate is the engine's whole report: the digest it names, and the source's pages, each
/// with its own size and rotation, read back by a separate engine call.
fn validate(
    source: &Path,
    candidate: &Path,
    report: &Value,
    handle: &Handle,
) -> Result<(), &'static str> {
    let cancelled = || handle.cancelled();
    let unreadable = "check:copy-unreadable";
    let digest = super::models::hash(candidate, &cancelled).ok_or(unreadable)?;
    if let Some(named) = report["resultSha256"].as_str()
        && named != digest
    {
        return Err("check:copy-digest-mismatch");
    }
    let before = engine::read_page_sizes_cancellable(source, &cancelled)
        .map_err(|_| "check:source-unreadable")?;
    if cancelled() {
        return Err("cancelled");
    }
    let after =
        engine::read_page_sizes_cancellable(candidate, &cancelled).map_err(|_| unreadable)?;
    (before.page_count == after.page_count && before.pages == after.pages)
        .then_some(())
        .ok_or("check:page-layout-mismatch")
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
            json!({"kind": "ocr-pages", "options": {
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
            assert_eq!(
                validate(
                    &input,
                    &input,
                    &json!({"resultSha256":"different"}),
                    &uninterrupted
                ),
                Err("check:copy-digest-mismatch")
            );
            assert!(validate(&input, &input, &json!({}), &uninterrupted).is_ok());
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
