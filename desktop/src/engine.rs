//! The one engine client. It spawns `evb-engine` from the directory of this
//! executable: `run` for one job, `view` for the long-lived process that
//! serves one open document. Every reply is checked once, here at the pipe
//! (W2). The UI process never parses document bytes or pixels (D09).
use crate::jobs::scratch::OwnedScratch;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    env, fmt, fs,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    process::{self, Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A reply line longer than this is a protocol fault, not a document.
const MAX_REPLY_BYTES: u64 = 64 << 20;
/// How long a `run` engine may take to exit after its result.
pub const RUN_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an engine that closed its pipe may take to leave its exit status.
const CRASH_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageSize {
    pub page_number: u32,
    /// Origin of the crop box in PDF user space.
    pub x_points: f64,
    pub y_points: f64,
    /// Crop box size before the page's /Rotate.
    pub width_points: f64,
    pub height_points: f64,
    pub rotation: i64,
    pub user_unit: f64,
    /// True when the page dictionary carries a non-empty `/VP` measurement viewport.
    #[serde(default)]
    pub has_viewport: bool,
    /// What tells this page from others of its size, where `read_page_marks` asked for it.
    #[serde(default)]
    mark: Option<String>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageSizes {
    pub page_count: u32,
    pub pages: Vec<PageSize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserReason {
    AnnotationGone,
    ReadOnlyLabel,
    LockedNote,
    LockedReply,
    IncompleteThread,
    FreeTextEmpty,
    TextBoxMoved,
    FreeTextDraftKept,
    InkTooShort,
    InkTooComplex,
    MarkupFragments(usize),
    ImageFormat,
    ImageTooLarge,
    ImageHtml,
    ImageBytesMissing,
    ImageDamaged,
    /// A picture Save cannot write: its page number and its size in pixels.
    PictureUnwritable {
        page: usize,
        width: usize,
        height: usize,
    },
    FinishNote,
    FinishPicture,
    FinishPageOperation,
    PictureKept,
    /// The page of a picture that Undo brought back and nothing holds any more.
    PictureLost(usize),
    DocumentNotEditable,
    HistoryBusy,
    HistoryAfterSave,
    HistoryFileChanged,
    SaveReadingAnnotations,
    SignedOriginal,
    AnnotationsUnreadable,
    SaveApplyingOcr,
    BookmarkDepth(usize),
    RecoveryNoteTooLong,
    OutputNameTaken,
    PublicationUncertain,
    /// The disk with the app's own data has no room. Another place for the file does not help.
    AppDiskFull(PathBuf),
    /// The disk with the temporary files has no room for a Save. The app may still protect the edits.
    TemporaryDiskFull(PathBuf),
    /// Another Save may still change this file, and the lock in this folder that would tell cannot be used.
    SaveUnknown(PathBuf),
    /// Nobody can say whether the working copy took the change.
    ChangeUncertain,
    CapturePixels(usize),
    CaptureMiB(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub code: String,
    pub message: String,
    pub(crate) user_reason: Option<UserReason>,
}

impl Error {
    pub(crate) fn new(code: &str, message: impl fmt::Display) -> Self {
        Self {
            code: code.into(),
            message: message.to_string(),
            user_reason: None,
        }
    }
    pub(crate) fn with_reason(mut self, reason: UserReason) -> Self {
        self.user_reason = Some(reason);
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::new("io", error)
    }
}

/// Reads the page count and page sizes of one PDF through the real engine.
/// Decodes straight into `PageSizes` from the pipe without building a `Value` tree.
pub fn read_page_sizes(pdf: &Path) -> Result<PageSizes, Error> {
    let scratch = Scratch::create()?;
    let job = json!({ "kind": "pdf-operation", "options": { "operation": "readPageSizes" } });
    let report = run_typed::<PageSizesReport>(&[pdf], &scratch, job)?.report;
    validate_page_sizes(report.data)
}

/// A mark of what each page paints: moving a page takes its mark along. Pages without any are `None`.
/// Reads every page's content and pictures, so only a worker may ask.
pub fn read_page_marks(pdf: &Path) -> Result<Vec<Option<String>>, Error> {
    let scratch = Scratch::create()?;
    let job = json!({ "kind": "pdf-operation",
        "options": { "operation": "readPageSizes", "afterPage": 1 } });
    let report = run_typed::<PageSizesReport>(&[pdf], &scratch, job)?.report;
    let sizes = validate_page_sizes(report.data)?;
    Ok(sizes.pages.into_iter().map(|page| page.mark).collect())
}

/// Reads and validates page sizes while allowing a stopped job to reap its child.
pub fn read_page_sizes_cancellable(
    pdf: &Path,
    stopped: &dyn Fn() -> bool,
) -> Result<PageSizes, Error> {
    let scratch = Scratch::create()?;
    let job = json!({ "kind": "pdf-operation", "options": { "operation": "readPageSizes" } });
    let report = run_cancellable_typed::<PageSizesReport>(
        &engine_path()?,
        &[pdf],
        &scratch,
        job,
        stopped,
        |_| {},
    )?
    .report;
    validate_page_sizes(report.data)
}

/// The PDF catalog is optional. Failure to resolve an opening destination
/// must not make an otherwise readable document fail to open.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfCatalog {
    opening_page_index: Option<u32>,
    /// The `/PageLabels` ranges (A15, M15), unless they could not be read.
    #[serde(default)]
    page_labels: Option<Value>,
    /// An XFA form the viewer cannot run, which the reader is told about.
    #[serde(default)]
    pub xfa_form: Option<XfaForm>,
    #[serde(default)]
    pub right_to_left: bool,
    /// Whether the document carries document-wide attachments (`/Names /EmbeddedFiles`, `/AF`, `/Collection`).
    #[serde(default)]
    pub has_attachments: bool,
    /// Whether the document carries document metadata (trailer `/Info` or catalog `/Metadata`).
    #[serde(default)]
    pub has_metadata: bool,
    #[serde(default)]
    pub extras_unknown: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum XfaForm {
    /// No AcroForm field is left to show.
    Pure,
    /// Standard fields stay visible beside the XFA behavior.
    Hybrid,
}

impl PdfCatalog {
    /// The printed labels of a `count`-page document; ordinals when the
    /// catalog has none or could not read them (`pageLabelsError`).
    pub fn page_labels(&self, count: usize) -> crate::page_labels::PageLabels {
        self.page_labels
            .clone()
            .map(|ranges| crate::page_labels::PageLabels::from_report(ranges, count))
            .unwrap_or_default()
    }

    pub fn opening_page(&self, count: usize) -> Option<usize> {
        let index = self.opening_page_index? as usize;
        (index < count).then(|| index + 1)
    }
}

/// What the first page needs, without the bookmarks: a long outline must not
/// delay it. The document's import reads the complete catalog.
pub fn read_pdf_catalog(pdf: &Path) -> Result<PdfCatalog, Error> {
    #[derive(Deserialize)]
    struct Report {
        data: PdfCatalog,
    }
    let scratch = Scratch::create()?;
    let job = json!({ "kind": "pdf-operation", "options": { "operation": "readOpeningCatalog" } });
    Ok(run_typed::<Report>(&[pdf], &scratch, job)?.report.data)
}

/// The same length/mtime pair the view engine uses to fence its open handle.
pub fn file_revision(path: &Path) -> Result<String, Error> {
    revision_of(&fs::metadata(path)?)
}

/// `file_revision` of the file an open handle reads, wherever its name now is.
pub fn handle_revision(file: &fs::File) -> Result<String, Error> {
    revision_of(&file.metadata()?)
}

/// `file_revision` of the file version that a store witness names.
pub fn witness_revision(witness: &str) -> Option<String> {
    let (size, modified) = crate::store::witness::size_and_mtime(witness)?;
    Some(format!("{size}-{modified}"))
}

fn revision_of(metadata: &fs::Metadata) -> Result<String, Error> {
    let modified = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Error::new("revision", error))?
        .as_nanos();
    Ok(format!("{}-{modified}", metadata.len()))
}

/// A finished durable job: its report, and its output file, which lives in
/// the caller's scratch until the caller drops it.
pub struct Outcome {
    pub output: Option<PathBuf>,
    pub report: Value,
}

/// Runs one durable job through `evb-engine run` and waits for it.
pub fn run(inputs: &[&Path], scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
    let outcome = run_typed::<Value>(inputs, scratch, job)?;
    Ok(Outcome {
        output: outcome.output,
        report: outcome.report,
    })
}

/// Runs one durable job through `evb-engine run`, reporting progress and killing
/// the engine promptly when `stopped` answers `true`.
pub fn run_cancellable(
    inputs: &[&Path],
    scratch: &Scratch,
    job: Value,
    stopped: &dyn Fn() -> bool,
    mut on_progress: impl FnMut(u32, u32),
) -> Result<Outcome, Error> {
    run_reporting(inputs, scratch, job, stopped, |progress| {
        on_progress(progress.completed, progress.total)
    })
}

/// The same run, with all the engine says about where it is.
pub fn run_reporting(
    inputs: &[&Path],
    scratch: &Scratch,
    job: Value,
    stopped: &dyn Fn() -> bool,
    on_progress: impl FnMut(Progress),
) -> Result<Outcome, Error> {
    let outcome = run_cancellable_typed::<Value>(
        &engine_path()?,
        inputs,
        scratch,
        job,
        stopped,
        on_progress,
    )?;
    Ok(Outcome {
        output: outcome.output,
        report: outcome.report,
    })
}

/// The same cancellable process, with a typed report decoded directly from its pipe.
pub(crate) fn run_cancellable_typed<R: DeserializeOwned + Send + 'static>(
    engine: &Path,
    inputs: &[&Path],
    scratch: &Scratch,
    job: Value,
    stopped: &dyn Fn() -> bool,
    mut on_progress: impl FnMut(Progress),
) -> Result<TypedOutcome<R>, Error> {
    if stopped() {
        return Err(Error::new("cancelled", "Cancelled"));
    }
    let (sender, events) = mpsc::channel();
    let mut process = RunProcess::spawn_typed_with_budget::<R>(
        engine,
        inputs,
        &scratch.0,
        &job,
        run_budget(1),
        move |event| {
            let _ = sender.send(event);
        },
    )?;
    #[cfg(test)]
    watch::tell(|| watch::Seen::Started(job_name(&job)));
    // An engine whose exit is not proven may still write to its scratch.
    let gone = |ended: Result<(), Error>| ended.inspect_err(|_| scratch.keep());
    let result = loop {
        if stopped() {
            let _ = gone(process.kill());
            return Err(Error::new("cancelled", "Cancelled"));
        }
        match events.recv_timeout(Duration::from_millis(40)) {
            Ok(RunEvent::Progress(progress)) => {
                on_progress(progress);
            }
            Ok(RunEvent::Finished(result)) => break result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(Error::new("exited", "the engine ended without a reply"));
            }
        }
    };
    // A `run` engine exits after its result. Letting it, rather than closing
    // the job under it, also lets the Windows launcher exit cleanly.
    match &result {
        Ok(_) => {
            let exit = process.engine.finish(RUN_EXIT_TIMEOUT, stopped);
            gone(exit.map_err(Into::into))?;
        }
        Err(error) => {
            log_failed_job(&job, error);
            process.report_failure(&job_name(&job), error);
            gone(process.kill())?;
        }
    }
    let result = result?;
    #[cfg(test)]
    watch::tell(|| watch::Seen::Answered);
    Ok(TypedOutcome {
        output: result.output.map(|name| scratch.0.join(name)),
        report: result.report,
    })
}

/// Lets a test see each job of its thread start and answer.
#[cfg(test)]
pub mod watch {
    use std::cell::RefCell;

    #[derive(Clone, Debug, PartialEq)]
    pub enum Seen {
        Started(String),
        Answered,
    }

    type Watcher = Box<dyn FnMut(Seen)>;

    thread_local! {
        pub(crate) static FAIL_READER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(crate) static FAIL_KILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(crate) static FAILED_PID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
    }

    pub fn set(watcher: Option<Watcher>) {
        WATCHER.set(watcher);
    }

    pub(super) fn tell(seen: impl FnOnce() -> Seen) {
        WATCHER.with_borrow_mut(|watcher| {
            if let Some(watcher) = watcher {
                watcher(seen());
            }
        });
    }
}

/// Writes why a job failed to the app's log, whichever way it was run and whatever its caller shows.
pub(crate) fn log_failed_job(job: &Value, error: &Error) {
    log::warn!(
        "Engine job {} failed: {}: {}",
        job_name(job),
        error.code,
        error.message
    );
}

/// The kind of a job and its operation, both names of ours.
pub(crate) fn job_name(job: &Value) -> String {
    let options = &job["options"];
    let detail = options["operation"].as_str().or(options["kind"].as_str());
    format!(
        "{}{}",
        job["kind"].as_str().unwrap_or("unknown"),
        detail.map(|name| format!(" {name}")).unwrap_or_default()
    )
}

pub(crate) struct TypedOutcome<R> {
    output: Option<PathBuf>,
    pub(crate) report: R,
}

/// Runs one durable job through `evb-engine run`, streaming its reply directly
/// into `R` without an intermediate `serde_json::Value` tree.
fn run_typed<R: DeserializeOwned + Send>(
    inputs: &[&Path],
    scratch: &Scratch,
    job: Value,
) -> Result<TypedOutcome<R>, Error> {
    let budget = run_budget(1);
    let request = build_run_request(inputs, &scratch.0, &job, budget)?;
    let mut line = serde_json::to_vec(&request).map_err(|error| Error::new("request", error))?;
    line.push(b'\n');
    let mut engine =
        Engine::spawn_with_options(&engine_path()?, "run", launch_options_for_job(&job))?;
    #[cfg(test)]
    watch::tell(|| watch::Seen::Started(job_name(&job)));
    let mut stdin = engine.child.stdin.take().expect("piped stdin");
    let stdout = engine.child.stdout.take().expect("piped stdout");
    stdin.write_all(&line)?;
    drop(stdin);
    let reader = BufReader::new(stdout.take(MAX_REPLY_BYTES));
    let result = parse_job_reply::<R>(reader, &mut |_| (), catalog_job(&job));
    if let Err(error) = &result {
        log_failed_job(&job, error);
        engine.report_failure(&job_name(&job), error);
    }
    // A `run` engine exits after its result. Letting it, rather than closing
    // the job under it, also lets the Windows launcher exit cleanly.
    match &result {
        Ok(_) => engine.finish(RUN_EXIT_TIMEOUT, &|| false)?,
        Err(_) => engine.kill()?,
    }
    let result = result?;
    #[cfg(test)]
    watch::tell(|| watch::Seen::Answered);
    Ok(TypedOutcome {
        output: result.output.map(|name| scratch.0.join(name)),
        report: result.report,
    })
}

/// What a `run` engine reports, checked at the pipe.
#[derive(Debug)]
pub struct Progress {
    pub completed: u32,
    pub total: u32,
    pub phase: Option<String>,
    pub page: Option<u32>,
    /// The input the phase and pages belong to, counted from 0.
    pub input: Option<u32>,
    pub pages: Option<u32>,
}

#[derive(Debug)]
pub enum RunEvent<R = Value> {
    Progress(Progress),
    /// The last event: the job's result, its error, or a broken stream.
    Finished(Result<JobResult<R>, Error>),
}

/// Ceiling on the CPU threads one `evb-engine` process runs at once, matching
/// `evb_native_support::MAX_WORKER_THREADS` and `evb_native_support::batch`.
#[cfg(any(windows, test))]
const ENGINE_MAX_WORKERS: u64 = 16;
#[cfg(any(windows, test))]
const ENGINE_MEMORY_RESERVE_MB: u64 = 256;
#[cfg(any(windows, test))]
const ENGINE_MEMORY_PER_WORKER_MB: u64 = 384;

/// Per-job resource budget passed on `evb-engine run` requests (PR-P08).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobBudget {
    pub cores: usize,
    pub memory_mb: u64,
}

impl JobBudget {
    /// Worker threads `evb-engine` derives from this budget. Single desktop
    /// owner of the engine's worker count formula.
    #[cfg(any(windows, test))]
    pub(crate) fn workers(self) -> usize {
        (self.memory_mb.saturating_sub(ENGINE_MEMORY_RESERVE_MB) / ENGINE_MEMORY_PER_WORKER_MB)
            .min(self.cores as u64)
            .clamp(1, ENGINE_MAX_WORKERS) as usize
    }
}

/// Computes a per-job `cores` and `memoryMb` budget from live host availability
/// divided across `active_jobs` concurrent job processes (PR-P08).
pub fn job_budget_for(
    logical_cpus: usize,
    available_ram_bytes: Option<u64>,
    total_ram_bytes: Option<u64>,
    active_jobs: usize,
) -> JobBudget {
    let slots = active_jobs.max(1);
    let cores = (logical_cpus.max(1) / slots).max(1);
    let total = total_ram_bytes.filter(|&bytes| bytes > 0);
    let available = available_ram_bytes.map(|bytes| total.map_or(bytes, |cap| bytes.min(cap)));
    let pool = available
        .or_else(|| total.map(|b| b / 2))
        .unwrap_or(2048 << 20);
    let share = |bytes: u64| (bytes >> 20) / (slots as u64);
    let nominal = share(pool).max(512);
    JobBudget {
        cores,
        // Keep the usual floor unless it promises more than the known ceiling.
        memory_mb: total.map_or(nominal, |cap| {
            nominal.min(share(available.unwrap_or(cap)).max(1))
        }),
    }
}

pub(crate) fn is_background_job(job: &Value) -> bool {
    match job["kind"].as_str() {
        Some("ocr") => !job["options"]["selectOnly"].as_bool().unwrap_or(false),
        Some("scan-convert") => {
            job["options"]["preview"].is_null() && job["options"]["calibrate"].is_null()
        }
        Some("scan-detect" | "optimize" | "djvu-to-pdf" | "images-to-pdf") => true,
        _ => false,
    }
}

pub(crate) fn launch_options_for_job_on(
    job: &Value,
    host: crate::ledger::resources::Resources,
) -> crate::windows_job::LaunchOptions {
    crate::windows_job::LaunchOptions {
        below_normal_priority: job["kind"] == "ocr-scan-language"
            || crate::jobs::detect_host_tier(host.cpus, host.scheduling_memory())
                == crate::jobs::HostTier::Low
                && is_background_job(job),
    }
}

pub(crate) fn launch_options_for_job(job: &Value) -> crate::windows_job::LaunchOptions {
    launch_options_for_job_on(job, crate::ledger::resources::Resources::current())
}

/// Memory for a persistent viewing session, not a background conversion.
pub fn job_budget(active_jobs: usize) -> JobBudget {
    budget(active_jobs, false)
}

pub(crate) fn run_budget(active_jobs: usize) -> JobBudget {
    budget(active_jobs, true)
}

fn budget(active_jobs: usize, background: bool) -> JobBudget {
    let host = crate::ledger::resources::Resources::current();
    let available = crate::ledger::host_available_memory_or_last()
        .or_else(crate::ledger::resources::memory_override);
    let (cpus, available) = if background {
        host.worker(available)
    } else {
        (host.cpus, available)
    };
    job_budget_for(cpus, available, host.total, active_jobs)
}

/// Builds the JSON payload sent to `evb-engine run` (always carrying `cores` and `memoryMb`).
pub(crate) fn build_run_request(
    inputs: &[&Path],
    scratch: &Path,
    job: &Value,
    budget: JobBudget,
) -> Result<Value, Error> {
    Ok(json!({
        "inputs": serde_json::to_value(inputs).map_err(|error| Error::new("request", error))?,
        "scratch": serde_json::to_value(scratch).map_err(|error| Error::new("request", error))?,
        "job": job,
        "cores": budget.cores,
        "memoryMb": budget.memory_mb,
    }))
}

/// One `evb-engine run` process for one durable job. A thread forwards its
/// checked events until the result. Dropping it kills the engine.
pub struct RunProcess {
    engine: Engine,
}

impl RunProcess {
    /// Starts `engine` on one job whose scratch is `scratch`. `events`
    /// receives every progress event and then exactly one `Finished`.
    pub fn spawn(
        engine: &Path,
        inputs: &[&Path],
        scratch: &Path,
        job: &Value,
        events: impl FnMut(RunEvent) + Send + 'static,
    ) -> Result<Self, Error> {
        Self::spawn_with_budget(engine, inputs, scratch, job, run_budget(1), events)
    }

    /// Starts `engine` on one job with an explicit per-job resource `budget` (PR-P08).
    pub fn spawn_with_budget(
        engine: &Path,
        inputs: &[&Path],
        scratch: &Path,
        job: &Value,
        budget: JobBudget,
        events: impl FnMut(RunEvent) + Send + 'static,
    ) -> Result<Self, Error> {
        Self::spawn_typed_with_budget::<Value>(engine, inputs, scratch, job, budget, events)
    }

    fn spawn_typed_with_budget<R: DeserializeOwned + Send + 'static>(
        engine: &Path,
        inputs: &[&Path],
        scratch: &Path,
        job: &Value,
        budget: JobBudget,
        mut events: impl FnMut(RunEvent<R>) + Send + 'static,
    ) -> Result<Self, Error> {
        let request = build_run_request(inputs, scratch, job, budget)?;
        let mut line =
            serde_json::to_vec(&request).map_err(|error| Error::new("request", error))?;
        line.push(b'\n');
        let mut engine = Engine::spawn_with_options(engine, "run", launch_options_for_job(job))?;
        engine.probe = matches!(
            job["kind"].as_str(),
            Some("ocr-language" | "ocr-scan-language")
        );
        let mut stdin = engine.child.stdin.take().expect("piped stdin");
        let stdout = engine.child.stdout.take().expect("piped stdout");
        let catalog = catalog_job(job);
        #[cfg(test)]
        if watch::FAIL_READER.take() {
            return Err(io::Error::other("event thread unavailable").into());
        }
        thread::Builder::new()
            .name("evb-run-events".into())
            .spawn(move || {
                // Only here, where the caller already holds the engine: one that does not read holds
                // this write until it is killed. What went wrong is in the reply or its absence.
                let _ = stdin.write_all(&line);
                drop(stdin);
                let reader = BufReader::new(stdout.take(MAX_REPLY_BYTES));
                let result = parse_job_reply::<R>(
                    reader,
                    &mut |progress| events(RunEvent::Progress(progress)),
                    catalog,
                );
                events(RunEvent::Finished(result));
            })?;
        Ok(Self { engine })
    }

    pub fn id(&self) -> u32 {
        self.engine.child.id()
    }

    /// See [`Engine::report_failure`].
    pub fn report_failure(&mut self, work: &str, error: &Error) {
        self.engine.report_failure(work, error);
    }

    /// Kills the engine and returns once it is gone, with its whole job on
    /// Windows. An error means its exit is not proven.
    pub fn kill(mut self) -> Result<(), Error> {
        Ok(self.engine.kill()?)
    }

    /// Gives the engine `timeout` to exit after its result, then kills it.
    pub fn finish(mut self, timeout: Duration) -> Result<(), Error> {
        Ok(self.engine.finish(timeout, &|| false)?)
    }
}

/// Flat wire representation of an `evb-engine run` NDJSON event. Avoiding
/// `#[serde(tag = "type")]` lets serde stream `result` directly into `R`
/// without buffering the whole reply into an internal `Content` tree.
#[derive(Deserialize)]
struct RawEvent<R> {
    #[serde(rename = "type")]
    kind: String,
    completed: Option<u32>,
    total: Option<u32>,
    phase: Option<String>,
    page: Option<u32>,
    input: Option<u32>,
    pages: Option<u32>,
    result: Option<JobResult<R>>,
    code: Option<String>,
    message: Option<String>,
}

/// A job's result: its output, relative to the job's scratch, and its report.
#[derive(Debug, Deserialize)]
pub struct JobResult<R = Value> {
    pub output: Option<String>,
    pub report: R,
}

#[derive(Deserialize)]
struct PageSizesReport {
    data: PageSizes,
}

/// The trust boundary for engine replies (W2): one check, here. An output
/// is a relative path inside the job's scratch (`<job>/output`).
#[cfg(test)]
fn parse_reply(
    reader: impl BufRead,
    progress: &mut dyn FnMut(Progress),
) -> Result<JobResult, Error> {
    parse_reply_typed::<Value>(reader, progress)
}

fn catalog_job(job: &Value) -> bool {
    job["kind"] == "pdf-operation" && job["options"]["operation"] == "readCatalog"
}

/// Whether an engine of this process has said anything that could be read.
static ANSWERED: AtomicBool = AtomicBool::new(false);

/// An engine that has answered once can start, whatever a file did to it since.
#[cfg(not(test))]
pub(crate) fn answered() -> bool {
    ANSWERED.load(Ordering::Relaxed)
}

/// The tests of one process share the engines, but not what they expect of them.
#[cfg(test)]
pub(crate) fn answered() -> bool {
    ANSWERED_HERE.get()
}

#[cfg(test)]
thread_local! {
    pub(crate) static ANSWERED_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Our own codes for a reply that never came or cannot be read count as silence.
/// An engine can use them too, which then only counts for less.
fn is_answer<R>(result: &Result<JobResult<R>, Error>) -> bool {
    match result {
        Ok(_) => true,
        Err(error) => !matches!(error.code.as_str(), "exited" | "io" | "protocol"),
    }
}

/// Only the complete catalog carries recursive bookmark trees. Keep ordinary
/// typed job replies streaming; capture this report raw before bounded decode.
fn parse_job_reply<R: DeserializeOwned + Send>(
    reader: impl BufRead,
    progress: &mut dyn FnMut(Progress),
    catalog: bool,
) -> Result<JobResult<R>, Error> {
    if !catalog {
        let result = parse_reply_typed(reader, progress);
        ANSWERED.fetch_or(is_answer(&result), Ordering::Relaxed);
        return result;
    }
    let raw = parse_reply_typed::<Box<serde_json::value::RawValue>>(reader, progress);
    ANSWERED.fetch_or(is_answer(&raw), Ordering::Relaxed);
    let raw = raw?;
    let report = crate::bounded_json::from_slice(raw.report.get().as_bytes())
        .map_err(|error| Error::new("protocol", error))?;
    Ok(JobResult {
        output: raw.output,
        report,
    })
}

/// Streams NDJSON replies from `evb-engine run` directly into `R`.
fn parse_reply_typed<R: DeserializeOwned>(
    reader: impl BufRead,
    progress: &mut dyn FnMut(Progress),
) -> Result<JobResult<R>, Error> {
    let stream = serde_json::Deserializer::from_reader(reader).into_iter::<RawEvent<R>>();
    for item in stream {
        let event = item.map_err(|error| {
            if error.is_io() {
                Error::new("io", error)
            } else {
                Error::new("protocol", error)
            }
        })?;
        let result = match event.kind.as_str() {
            "progress" => {
                let (Some(completed), Some(total)) = (event.completed, event.total) else {
                    return Err(Error::new("protocol", "malformed progress reply"));
                };
                progress(Progress {
                    completed,
                    total,
                    phase: event.phase,
                    page: event.page,
                    input: event.input,
                    pages: event.pages,
                });
                continue;
            }
            "error" => {
                let (Some(code), Some(message)) = (event.code, event.message) else {
                    return Err(Error::new("protocol", "malformed error reply"));
                };
                return Err(Error::new(&code, message));
            }
            "result" => event
                .result
                .ok_or_else(|| Error::new("protocol", "missing result payload"))?,
            _ => return Err(Error::new("protocol", "unknown engine event type")),
        };
        if let Some(name) = &result.output {
            let mut parts = Path::new(name).components().peekable();
            if parts.peek().is_none() || !parts.all(|part| matches!(part, Component::Normal(_))) {
                return Err(Error::new("protocol", "an output outside the job scratch"));
            }
        }
        return Ok(result);
    }
    Err(Error::new("exited", "engine exited without a reply"))
}

/// Parses and validates a `readPageSizes` NDJSON stream directly into `PageSizes`.
#[cfg(test)]
fn parse_page_sizes_reply(reader: impl BufRead) -> Result<PageSizes, Error> {
    let report = parse_reply_typed::<PageSizesReport>(reader, &mut |_| ())?.report;
    validate_page_sizes(report.data)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewSheet {
    pub number: u32,
    pub output_count: u32,
    pub width: f64,
    pub height: f64,
    pub placements: Vec<Placement>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Placement {
    pub page: u32,
    matrix: [f64; 6],
    form_matrix: [f64; 6],
}

/// The engine owns grouping. Verify the report against the reopened file, including
/// the distinction between a one-page preview and the whole output.
pub(crate) fn layout_result(
    report: &Value,
    sizes: &PageSizes,
    sources: u32,
    payload: &Value,
) -> Result<(u32, Option<PreviewSheet>), Error> {
    let invalid = || Error::new("protocol", "Incomplete print layout");
    let count = sizes.page_count;
    if count == 0 || count > sources || report["pageCount"] != count {
        return Err(invalid());
    }
    let preview = &report["data"]["preview"];
    if payload["renderPreview"] != true {
        // Legacy Print receives a selected PDF. Reject a truncated file even if
        // the writer reports exactly the number of sheets it managed to write.
        let expected = match payload.as_str().and_then(|s| s.split_once(' ')) {
            Some(("single", _)) => sources,
            Some(("facing", _)) => sources.div_ceil(2),
            Some(("facing-first-single", _)) => 1 + sources / 2,
            _ => count,
        };
        if !preview.is_null() || count != expected {
            return Err(invalid());
        }
        return Ok((count, None));
    }
    let sheet: PreviewSheet = serde_json::from_value(preview.clone()).map_err(|_| invalid())?;
    let [page] = sizes.pages.as_slice() else {
        return Err(invalid());
    };
    if sheet.number == 0
        || sheet.number > sheet.output_count
        || payload["sheet"]
            .get(1)
            .map_or(sheet.output_count > sources, |total| {
                *total != sheet.output_count
            })
        || payload["previewPage"] != sheet.number
        || !(1..=2).contains(&sheet.placements.len())
        || ![
            (sheet.width, page.width_points),
            (sheet.height, page.height_points),
        ]
        .iter()
        .all(|(a, b)| *a > 0. && (a - b).abs() < 0.01)
        || sheet.placements.iter().any(|p| {
            !(1..=sources).contains(&p.page)
                || !p.matrix.iter().chain(&p.form_matrix).all(|v| v.is_finite())
        })
        || sheet.placements.windows(2).any(|p| {
            let (left, right) = (p[0].page, p[1].page);
            if payload["direction"] == "rtl" {
                left <= right
            } else {
                left >= right
            }
        })
    {
        return Err(invalid());
    }
    Ok((count, Some(sheet)))
}

/// Checks a `readPageSizes` report once, where it is read.
fn validate_page_sizes(mut sizes: PageSizes) -> Result<PageSizes, Error> {
    let numbered = sizes
        .pages
        .iter()
        .enumerate()
        .all(|(index, page)| page.page_number as usize == index + 1);
    let sized = sizes.pages.iter().all(|page| {
        page.x_points.is_finite()
            && page.y_points.is_finite()
            && page.width_points.is_finite()
            && page.height_points.is_finite()
            && page.width_points > 0.0
            && page.height_points > 0.0
            && page.user_unit.is_finite()
            && page.user_unit > 0.0
    });
    if sizes.page_count as usize != sizes.pages.len() || !numbered || !sized {
        return Err(Error::new("protocol", "inconsistent page-size reply"));
    }
    sizes.pages.shrink_to_fit();
    Ok(sizes)
}

#[cfg(test)]
pub(crate) const NO_TEST_ENGINE: &str = "no-evb-engine-in-this-test";

pub fn engine_path() -> io::Result<PathBuf> {
    // An earlier job can leave an engine in a reused build folder. Only the ignored
    // tests require one, so any other test finds none, whatever lies there.
    #[cfg(test)]
    if !env::args().any(|arg| arg == "--ignored" || arg == "--include-ignored") {
        return Ok(env::current_exe()?.with_file_name(NO_TEST_ENGINE));
    }
    Ok(env::current_exe()?.with_file_name(format!("evb-engine{}", env::consts::EXE_SUFFIX)))
}

/// The engine process. Dropping it kills the engine.
struct Engine {
    child: Child,
    probe: bool,
    #[cfg(windows)]
    job: Option<crate::windows_job::Control>,
}

impl Engine {
    #[cfg(not(windows))]
    fn spawn_with_options(
        engine: &Path,
        mode: &str,
        options: crate::windows_job::LaunchOptions,
    ) -> io::Result<Self> {
        let mut command = Command::new(engine);
        command.arg(mode);
        #[cfg(unix)]
        if options.below_normal_priority {
            use std::os::unix::process::CommandExt as _;
            // SAFETY: `getpriority`/`setpriority` are async-signal-safe syscalls.
            unsafe {
                command.pre_exec(|| {
                    let current = libc::getpriority(libc::PRIO_PROCESS, 0);
                    let target = current.clamp(-20, 19).saturating_add(10).min(19);
                    let _ = libc::setpriority(libc::PRIO_PROCESS, 0, target);
                    Ok(())
                });
            }
        }
        #[cfg(not(unix))]
        let _ = options;
        Ok(Self {
            child: piped(command).spawn()?,
            probe: false,
        })
    }

    #[cfg(windows)]
    fn spawn_with_options(
        engine: &Path,
        mode: &str,
        options: crate::windows_job::LaunchOptions,
    ) -> io::Result<Self> {
        let (command, control) = crate::windows_job::command_with_options(
            &engine.with_file_name("evb-windows-job-launcher.exe"),
            engine,
            [mode],
            "",
            options,
        )?;
        Ok(Self {
            child: piped(command).spawn()?,
            probe: false,
            job: Some(control),
        })
    }

    /// Reports a crash if `error`, before anything ends the engine, comes from one.
    /// An engine that closed its pipe is given a moment to be gone.
    fn report_failure(&mut self, work: &str, error: &Error) {
        let mut status = None;
        if error.code == "exited" {
            let deadline = Instant::now() + CRASH_TIMEOUT;
            while status.is_none() && Instant::now() < deadline {
                status = self.child.try_wait().ok().flatten();
                thread::sleep(Duration::from_millis(1));
            }
        }
        crate::crash_report::record_engine(work, error, status);
    }

    /// Ends the engine and returns once it is gone. On Windows the launcher
    /// exits after the job has no process left.
    fn kill(&mut self) -> io::Result<()> {
        // The optional worker owns the read lease and scratch, even if its event thread
        // never started. Its caller and Quit have independent deadlines. Only this worker
        // stays behind to reap the child, without taking a normal job slot.
        let mut delay = Duration::from_millis(40);
        loop {
            match self.kill_once() {
                Err(_) if self.probe => {
                    thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(1));
                }
                result => return result,
            }
        }
    }

    fn kill_once(&mut self) -> io::Result<()> {
        #[cfg(test)]
        if watch::FAIL_KILL.take() {
            watch::FAILED_PID.set(self.child.id());
            return Err(io::Error::other("unconfirmed exit"));
        }
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        #[cfg(windows)]
        {
            // Keep the pipe open for the launcher's final "empty" report.
            // EOF is the fallback if it hasn't connected yet or we crash.
            if let Some(control) = self.job.as_mut()
                && control.write_all(b"q").is_err()
            {
                self.job = None;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if self.child.try_wait()?.is_some() {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        self.child.kill()?;
        self.child.wait().map(drop)
    }

    /// Gives the process `timeout` to exit on its own, then kills it.
    fn finish(&mut self, timeout: Duration, stopped: &dyn Fn() -> bool) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline && !stopped() {
            if self.child.try_wait()?.is_some() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.kill()
    }
}

fn piped(mut command: Command) -> Command {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

/// The engine's own tile limits, checked again on every tile reply.
const MAX_TILE_SIDE: u32 = 32_768;
const MAX_TILE_PIXELS: u64 = 16_777_216;
/// The largest viewer data or slice payload a view process sends.
const MAX_DATA_BYTES: usize = 256 << 20;

/// A sibling file the UI authorized for an indirect DjVu document, by the
/// component name its index uses.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ComponentGrant {
    pub name: String,
    pub path: PathBuf,
}

/// A request line to an `evb-engine view` process.
#[derive(Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    Open {
        watch_fonts: bool,
        path: PathBuf,
        revision: String,
        memory_mb: u64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        components: Vec<ComponentGrant>,
    },
    Render {
        generation: u64,
        page: u32,
        matrix: [f64; 6],
        width: u32,
        height: u32,
        opaque: bool,
        preview: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        view: Option<[i32; 4]>,
        slice: Value,
    },
    /// Reads a page for the tiles to come. Answered by `Data` without data.
    Prepare {
        generation: u64,
        page: u32,
        slice: Value,
    },
    Read {
        generation: u64,
        operation: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        page: Option<u32>,
        payload: Value,
    },
    /// One rectangle of a DjVu page. `width` and `height` are the page's
    /// device size after the clockwise `rotation`, and `rect` lies on it.
    DjvuRender {
        generation: u64,
        page: u32,
        width: u32,
        height: u32,
        rotation: u16,
        rect: [u32; 4],
        max_bytes: u64,
    },
    /// A `djvu-read` task answered from the open DjVu document.
    DjvuRead {
        generation: u64,
        task: Value,
    },
    Intern {
        digest: String,
        document: String,
    },
    /// Cancels queued engine requests at or below `generation`.
    Cancel {
        generation: u64,
    },
    Release,
    Close,
}

/// A checked reply from a view process.
#[derive(Clone, Debug)]
pub enum Reply {
    Opened,
    Interned(String),
    /// A DjVu document opened, with its page count and upright page sizes.
    DjvuOpened(DjvuDocument),
    Tile(Tile),
    /// A tile of a page that does not show everything. Only a view that tells
    /// the reader so may take it. Nothing stores it.
    PartialTile(Tile, Flaw),
    DjvuTile(DjvuTile),
    Data {
        generation: u64,
        data: Option<Value>,
        payload: Vec<u8>,
    },
    Released,
    Closed,
    /// The engine refused or failed one request. The process stays usable.
    Failed {
        generation: Option<u64>,
        error: Error,
    },
}

/// Why a painted page does not show everything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flaw {
    /// A part of the page or of a picture on it is damaged and blank.
    Damaged,
    /// Text whose font is neither in the PDF nor installed.
    MissingText,
}

/// Straight RGBA rows of one rendered tile.
#[derive(Clone, Debug)]
pub struct Tile {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// The engine reused its prepared page instead of preparing one.
    pub reused: bool,
    pub substituted: bool,
    pub font_change: Option<FontChange>,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DjvuPageSize {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    /// Degrees from raw to upright pixels: 0, 90, 180 or 270.
    #[serde(default)]
    pub rotation: u16,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DjvuDocument {
    /// Counts the DjVu documents this process opened.
    pub epoch: u64,
    pub page_count: u32,
    pub doc_type: String,
    /// `None` for a page whose component the engine could not read.
    pub pages: Vec<Option<DjvuPageSize>>,
}

/// Work a DjVu session did since it opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DjvuCounters {
    pub epoch: u64,
    pub component_reads: u64,
    pub decodes: u64,
    pub retained_bytes: u64,
}

/// Straight RGBA rows of one DjVu rectangle, `4 × width` bytes per row.
#[derive(Clone, Debug)]
pub struct DjvuTile {
    pub generation: u64,
    pub rect: [u32; 4],
    /// False when the page has no layer for the mode; the tile is white.
    pub present: bool,
    pub counters: DjvuCounters,
    pub pixels: Vec<u8>,
}

#[derive(Deserialize)]
struct Header {
    #[serde(flatten)]
    reply: WireReply,
    bytes: usize,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum WireReply {
    Opened {
        djvu: Option<DjvuDocument>,
    },
    Interned {
        digest: String,
    },
    Tile {
        generation: u64,
        width: u32,
        height: u32,
        reused: bool,
        partial: bool,
        missing_text: bool,
        #[serde(default)]
        substituted: bool,
        provisional: Option<u64>,
    },
    FontsChanged {
        generation: u64,
    },
    Data {
        generation: u64,
        data: Option<Value>,
    },
    DjvuTile {
        generation: u64,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        stride: u32,
        format: String,
        present: bool,
        counters: DjvuCounters,
    },
    Released,
    Closed,
    Error {
        generation: Option<u64>,
        code: String,
        message: String,
    },
}

/// The RGBA byte length of a tile the engine may send.
fn tile_bytes(width: u32, height: u32) -> Option<usize> {
    let pixels = u64::from(width) * u64::from(height);
    let admitted = pixels > 0 && width.max(height) <= MAX_TILE_SIDE && pixels <= MAX_TILE_PIXELS;
    admitted.then(|| pixels as usize * 4)
}

type FontChange = futures::future::Shared<futures::channel::oneshot::Receiver<()>>;

/// One wakeup shared by the tiles waiting on this process's font generation.
/// Dropping the process also releases waiters on its obsolete outlines.
#[derive(Default)]
struct FontEvents {
    generation: u64,
    waiting: Option<(futures::channel::oneshot::Sender<()>, FontChange)>,
}

impl FontEvents {
    fn advance(&mut self, generation: u64) {
        if generation > self.generation {
            self.generation = generation;
            if let Some((send, _)) = self.waiting.take() {
                let _ = send.send(());
            }
        }
    }

    fn changed_after(&mut self, seen: u64) -> FontChange {
        use futures::FutureExt;
        self.advance(seen);
        if seen < self.generation {
            let (send, receive) = futures::channel::oneshot::channel();
            let _ = send.send(());
            return receive.shared();
        }
        self.waiting
            .get_or_insert_with(|| {
                let (send, receive) = futures::channel::oneshot::channel();
                (send, receive.shared())
            })
            .1
            .clone()
    }
}

#[cfg(test)]
fn read_reply(reader: &mut impl BufRead) -> Result<Reply, Error> {
    read_view_reply(reader, &mut FontEvents::default())
}

/// The trust boundary for view replies (W2): the header, the declared
/// payload length against the tile size and limits, and the payload itself
/// are checked here once. A failure leaves the stream unusable.
fn read_view_reply(reader: &mut impl BufRead, fonts: &mut FontEvents) -> Result<Reply, Error> {
    let protocol = |message: String| Error::new("protocol", message);
    let Header { reply, bytes } = loop {
        let mut line = Vec::new();
        reader
            .by_ref()
            .take(MAX_REPLY_BYTES)
            .read_until(b'\n', &mut line)?;
        if line.is_empty() {
            return Err(Error::new("exited", "the view process ended"));
        }
        if line.pop() != Some(b'\n') {
            return Err(protocol("a reply header is truncated or too long".into()));
        }
        let frame: Header =
            serde_json::from_slice(&line).map_err(|error| protocol(error.to_string()))?;
        if let WireReply::FontsChanged { generation } = frame.reply {
            if frame.bytes != 0 {
                return Err(protocol("font notification has a payload".into()));
            }
            fonts.advance(generation);
        } else {
            break frame;
        }
    };
    let admitted = match &reply {
        WireReply::Tile { width, height, .. } => tile_bytes(*width, *height) == Some(bytes),
        WireReply::DjvuTile {
            width,
            height,
            stride,
            format,
            ..
        } => {
            format == "rgba8"
                && u64::from(*stride) == u64::from(*width) * 4
                && tile_bytes(*width, *height) == Some(bytes)
        }
        WireReply::Data { .. } => bytes <= MAX_DATA_BYTES,
        _ => bytes == 0,
    };
    if !admitted {
        return Err(protocol(format!("a reply declares {bytes} payload bytes")));
    }
    let mut payload = vec![0; bytes];
    reader
        .read_exact(&mut payload)
        .map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => protocol("a reply payload is truncated".into()),
            _ => error.into(),
        })?;
    Ok(match reply {
        WireReply::FontsChanged { .. } => unreachable!(),
        WireReply::Opened { djvu: None } => Reply::Opened,
        WireReply::Interned { digest } => Reply::Interned(digest),
        WireReply::Opened {
            djvu: Some(document),
        } => {
            let sized = document
                .pages
                .iter()
                .flatten()
                .all(|page| page.width > 0 && page.height > 0);
            if document.page_count as usize != document.pages.len() || !sized {
                return Err(protocol("inconsistent DjVu page sizes".into()));
            }
            Reply::DjvuOpened(document)
        }
        WireReply::Tile {
            generation,
            width,
            height,
            reused,
            partial,
            missing_text,
            substituted,
            provisional,
        } => {
            let tile = Tile {
                generation,
                width,
                height,
                reused,
                substituted,
                font_change: provisional.map(|seen| fonts.changed_after(seen)),
                pixels: payload,
            };
            if partial {
                Reply::PartialTile(tile, Flaw::Damaged)
            } else if missing_text {
                Reply::PartialTile(tile, Flaw::MissingText)
            } else {
                Reply::Tile(tile)
            }
        }
        WireReply::Data { generation, data } => Reply::Data {
            generation,
            data,
            payload,
        },
        WireReply::DjvuTile {
            generation,
            x,
            y,
            width,
            height,
            present,
            counters,
            ..
        } => Reply::DjvuTile(DjvuTile {
            generation,
            rect: [x, y, width, height],
            present,
            counters,
            pixels: payload,
        }),
        WireReply::Released => Reply::Released,
        WireReply::Closed => Reply::Closed,
        WireReply::Error {
            generation,
            code,
            message,
        } => Reply::Failed {
            generation,
            error: Error::new(&code, message),
        },
    })
}

/// Events delivered to a `Session` on its reply channel.
pub enum ReplyEvent {
    Reply(u64, Result<Reply, Error>),
    Wake,
}

/// Replies of view processes, each tagged with the epoch of its process.
pub type Replies = mpsc::Sender<ReplyEvent>;

/// One `evb-engine view` process. A thread forwards its checked replies
/// until the process ends or breaks the protocol.
pub struct ViewProcess {
    engine: Engine,
    stdin: BufWriter<ChildStdin>,
}

impl ViewProcess {
    pub fn spawn(replies: Replies, epoch: u64) -> Result<Self, Error> {
        let mut engine = Engine::spawn_with_options(
            &engine_path()?,
            "view",
            crate::windows_job::LaunchOptions::default(),
        )?;
        let stdin = engine.child.stdin.take().expect("piped stdin");
        let stdout = engine.child.stdout.take().expect("piped stdout");
        thread::Builder::new()
            .name("evb-view-replies".into())
            .spawn(move || {
                let mut reader = BufReader::with_capacity(1 << 16, stdout);
                let mut fonts = FontEvents::default();
                loop {
                    let reply = read_view_reply(&mut reader, &mut fonts);
                    if reply.is_ok() {
                        ANSWERED.store(true, Ordering::Relaxed);
                    }
                    let last = reply.is_err();
                    if replies.send(ReplyEvent::Reply(epoch, reply)).is_err() || last {
                        break;
                    }
                }
            })?;
        Ok(Self {
            engine,
            stdin: BufWriter::new(stdin),
        })
    }

    pub fn id(&self) -> u32 {
        self.engine.child.id()
    }

    pub fn send(&mut self, request: &Request) -> Result<(), Error> {
        serde_json::to_writer(&mut self.stdin, request)
            .map_err(|error| Error::new("request", error))?;
        self.stdin.write_all(b"\n")?;
        Ok(self.stdin.flush()?)
    }

    /// Ends a process that failed, and reports a crash. A process that closed
    /// its pipe is ending by itself. How it ended is awaited on a thread, as
    /// the caller may draw the window.
    pub fn fail(self, error: &Error) {
        self.fail_inner(
            error,
            #[cfg(test)]
            || {},
        );
    }

    #[cfg(all(test, unix))]
    fn fail_with_hook(self, error: &Error, before_end: impl FnOnce() + Send + 'static) {
        self.fail_inner(error, before_end);
    }

    fn fail_inner(self, error: &Error, #[cfg(test)] before_end: impl FnOnce() + Send + 'static) {
        let error = error.clone();
        let exited = error.code == "exited";
        let end = move || {
            #[cfg(test)]
            before_end();
            let mut engine = self.engine;
            engine.report_failure("view", &error);
            let _ = engine.kill();
        };
        if exited {
            // Without a thread the process is dropped, which kills it.
            let _ = thread::Builder::new()
                .name("evb-view-failed".into())
                .spawn(end);
        } else {
            end();
        }
    }

    /// Kills the process and returns once it is gone.
    pub fn kill(mut self) -> Result<(), Error> {
        Ok(self.engine.kill()?)
    }

    /// Gives the process `timeout` to exit after `close`, then kills it.
    pub fn finish(mut self, timeout: Duration) -> Result<(), Error> {
        Ok(self.engine.finish(timeout, &|| false)?)
    }
}

/// Private scratch for one job and its output, removed when dropped.
pub struct Scratch(
    PathBuf,
    // Held for its lock.
    Option<OwnedScratch>,
    // Whether dropping it leaves the files.
    AtomicBool,
);

impl Scratch {
    /// A folder the next start's sweep also removes if this process dies first: it can hold pages
    /// of the document.
    pub fn create() -> io::Result<Self> {
        match OwnedScratch::create(&crate::jobs::root()) {
            Ok(owned) => Ok(Self(
                owned.path().to_owned(),
                Some(owned),
                AtomicBool::new(false),
            )),
            // Documents still open where the shared root cannot be used or locked.
            Err(_) => Self::unlocked(),
        }
    }

    /// Known by the process id in its name (`jobs::scratch::sweep_unlocked`).
    fn unlocked() -> io::Result<Self> {
        // The page-size and catalog jobs can start in the same clock tick.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = env::temp_dir();
        let pid = process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!(
                "{}{pid}-{nanos}-{sequence}",
                crate::jobs::scratch::UNLOCKED_PREFIX
            ));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path, None, AtomicBool::new(false))),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Dropping it leaves the files, locked while this process runs.
    pub(crate) fn keep(&self) {
        self.2.store(true, Ordering::Relaxed);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if *self.2.get_mut() {
            if let Some(owned) = self.1.take() {
                owned.retain();
            }
            return;
        }
        // The owner of a locked folder removes it.
        if self.1.is_none() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_run_of_the_ignored_tests_uses_the_engine_beside_the_test_program() {
        let asked = env::args().any(|arg| arg == "--ignored" || arg == "--include-ignored");
        let beside = env::current_exe()
            .unwrap()
            .with_file_name(format!("evb-engine{}", env::consts::EXE_SUFFIX));
        assert_eq!(engine_path().unwrap() == beside, asked);
    }

    #[cfg(unix)]
    #[test]
    fn q85_scratch_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = Scratch::create().unwrap();
        let mode = fs::metadata(scratch.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn scratch_is_where_the_next_start_sweeps() {
        let scratch = Scratch::create().unwrap();
        assert_eq!(scratch.path().parent(), Some(&*crate::jobs::root()));
        assert!(
            scratch
                .path()
                .join(crate::jobs::scratch::OWNER_FILE)
                .is_file()
        );
        // Locked while this process lives.
        crate::jobs::scratch::sweep(&crate::jobs::root());
        assert!(scratch.path().is_dir());
        let path = scratch.path().to_owned();
        drop(scratch);
        assert!(!path.exists());
    }

    /// The caller draws the window, so it must not wait for the process.
    #[cfg(unix)]
    #[test]
    fn a_view_process_that_closed_its_pipe_is_ended_without_holding_the_caller() {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let process = ViewProcess {
            stdin: BufWriter::new(child.stdin.take().unwrap()),
            engine: Engine {
                child,
                probe: false,
            },
        };
        let (reaper_entered_tx, reaper_entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (returned_tx, returned_rx) = std::sync::mpsc::channel();
        let caller = thread::spawn(move || {
            let caller_id = thread::current().id();
            process.fail_with_hook(&Error::new("exited", "closed"), move || {
                let _ = reaper_entered_tx.send((thread::current().id(), caller_id));
                let _ = release_rx.recv();
            });
            let _ = returned_tx.send(());
        });
        let (reaper_id, caller_id) = reaper_entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("failure reaper never started");
        if reaper_id == caller_id {
            let _ = release_tx.send(());
            caller.join().unwrap();
            panic!("failed view process was reaped synchronously on the caller thread");
        }
        // The caller must return even while the detached reaper is still parked.
        let returned = returned_rx.recv_timeout(Duration::from_secs(30));
        let _ = release_tx.send(());
        caller.join().unwrap();
        returned.expect("caller waited for the failed view process instead of returning");
        // SAFETY: signal 0 only asks whether the process is there.
        let deadline = Instant::now() + Duration::from_secs(30);
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "failed view process survived");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn q85_run_refuses_non_utf8_input() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let path = Path::new(OsStr::from_bytes(b"bad\xff.png"));
        let scratch = Scratch::create().unwrap();
        let error = run_typed::<Value>(&[path], &scratch, json!({"kind": "combine"}))
            .err()
            .unwrap();
        assert_eq!(error.code, "request");
    }

    #[test]
    fn scratch_of_an_engine_that_may_still_run_stays() {
        let scratch = Scratch::create().unwrap();
        let path = scratch.path().to_owned();
        scratch.keep();
        drop(scratch);
        assert!(path.exists());
        fs::remove_dir_all(&path).unwrap();
    }

    #[test]
    fn concurrent_jobs_get_distinct_scratch_directories() {
        const JOBS: usize = 16;
        let start = std::sync::Barrier::new(JOBS);
        let jobs = thread::scope(|scope| {
            let workers: Vec<_> = (0..JOBS)
                .map(|_| {
                    scope.spawn(|| {
                        let mut held = Vec::new();
                        for _ in 0..8 {
                            start.wait();
                            held.push(Scratch::create());
                        }
                        held
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap())
                .collect::<io::Result<Vec<_>>>()
                .unwrap()
        });
        let paths: std::collections::HashSet<_> = jobs.iter().map(Scratch::path).collect();
        assert_eq!(paths.len(), jobs.len());
        assert!(paths.iter().all(|path| path.is_dir()));
    }

    #[cfg(windows)]
    #[test]
    fn a_probe_confirms_windows_child_exit_after_a_failed_stop() {
        let child = Command::new("cmd.exe")
            .args(["/d", "/c", "exit 0"])
            .spawn()
            .unwrap();
        let mut engine = Engine {
            child,
            probe: true,
            job: None,
        };
        watch::FAIL_KILL.set(true);
        engine.kill().unwrap();
        assert!(engine.child.try_wait().unwrap().is_some());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires evb-engine and evb-windows-job-launcher beside the test executable"]
    fn stop_running_view_without_a_supervisor_fault() {
        let engine_path = engine_path().unwrap();
        let (command, control) = crate::windows_job::command(
            &engine_path.with_file_name("evb-windows-job-launcher.exe"),
            &engine_path,
            ["view"],
            "",
        )
        .unwrap();
        let mut engine = Engine {
            child: piped(command).stderr(Stdio::piped()).spawn().unwrap(),
            probe: false,
            job: Some(control),
        };
        // A real reply proves that the launcher attached the engine to its
        // job. Keep stdin open so only the stop request can end the view.
        let stdin = engine.child.stdin.as_mut().unwrap();
        serde_json::to_writer(&mut *stdin, &Request::Release).unwrap();
        stdin.write_all(b"\n").unwrap();
        let stdout = engine.child.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            let _ = send.send(read_reply(&mut BufReader::new(stdout)));
        });
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(10)),
            Ok(Ok(Reply::Released))
        ));
        engine.kill().unwrap();
        assert!(engine.child.try_wait().unwrap().is_some());
        let mut diagnostic = String::new();
        engine
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut diagnostic)
            .unwrap();
        assert!(diagnostic.is_empty(), "{diagnostic}");
    }

    // Recorded from `evb-engine run` on the Nöldeke fixture (Appendix C).
    const NOLDEKE: &str = concat!(
        r#"{"type":"progress","completed":0,"total":1}"#,
        "\n",
        r#"{"type":"result","result":{"output":null,"kind":"pdf-operation","report":{"pageCount":0,"bytes":0,"appended":false,"data":{"pageCount":4,"pages":["#,
        r#"{"pageNumber":1,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":993.6,"rotation":0,"userUnit":1.0},"#,
        r#"{"pageNumber":2,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":1008.0,"rotation":0,"userUnit":1.0},"#,
        r#"{"pageNumber":3,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":993.6,"rotation":0,"userUnit":1.0},"#,
        r#"{"pageNumber":4,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":1008.0,"rotation":0,"userUnit":1.0}]}}}}"#,
        "\n",
    );

    #[test]
    fn opening_destination_uses_the_admitted_page_count_and_ignores_other_catalog_errors() {
        let catalog = serde_json::from_value::<PdfCatalog>(
            json!({"openingPageIndex": 4, "pageLabelsError": "unreadable"}),
        )
        .unwrap();
        assert_eq!(catalog.opening_page(5), Some(5));
        assert_eq!(catalog.opening_page(4), None);
        for value in [
            json!({"openingPageIndex": null}),
            json!({"openingPageIndexError": "invalid"}),
        ] {
            assert!(
                serde_json::from_value::<PdfCatalog>(value)
                    .unwrap()
                    .opening_page(12)
                    .is_none()
            );
        }
    }

    #[test]
    fn reads_the_engine_page_size_reply() {
        let sizes = parse_page_sizes_reply(NOLDEKE.as_bytes()).unwrap();
        assert_eq!(sizes.page_count, 4);
        assert_eq!(sizes.pages[1].height_points, 1008.0);

        // `hasViewport` decodes into `PageSize::has_viewport` (D49), and unknown future fields
        // decode cleanly without error.
        let with_viewport = NOLDEKE.replace(
            r#""pageNumber":2,"#,
            r#""pageNumber":2,"hasViewport":true,"#,
        );
        let sizes_viewport = parse_page_sizes_reply(with_viewport.as_bytes()).unwrap();
        assert!(sizes_viewport.pages[1].has_viewport);
        let mut expected_viewport = parse_page_sizes_reply(NOLDEKE.as_bytes()).unwrap();
        expected_viewport.pages[1].has_viewport = true;
        assert_eq!(sizes_viewport, expected_viewport);

        let with_unknown =
            NOLDEKE.replace(r#""pageNumber":2,"#, r#""pageNumber":2,"futureFlag":true,"#);
        let sizes_unknown = parse_page_sizes_reply(with_unknown.as_bytes()).unwrap();
        assert_eq!(sizes_unknown, sizes);
    }

    fn check_legacy_sheets(payload: &str, sources: u32, expected: u32) {
        let mut sizes = parse_page_sizes_reply(NOLDEKE.as_bytes()).unwrap();
        for n in [expected, expected - 1] {
            sizes.pages.truncate(n as usize);
            sizes.page_count = n;
            let report = json!({"pageCount":n,"data":{}});
            assert_eq!(
                layout_result(&report, &sizes, sources, &json!(payload)).is_ok(),
                n == expected,
                "{payload} returned {n} sheets for {sources} pages"
            );
            assert!(layout_result(&report, &sizes, sources, &json!({"viewMode":"facing"})).is_ok());
        }
    }

    #[test]
    fn legacy_facing_rejects_a_short_file_even_when_the_report_agrees() {
        check_legacy_sheets("facing landscape", 5, 3);
        check_legacy_sheets("facing auto", 4, 2);
    }

    #[test]
    fn legacy_cover_rejects_a_short_file_even_when_the_report_agrees() {
        check_legacy_sheets("facing-first-single portrait", 4, 3);
        check_legacy_sheets("facing-first-single auto", 5, 3);
    }

    #[test]
    fn layout_preview_transport_distinguishes_file_and_book_counts() {
        let mut sizes = parse_page_sizes_reply(NOLDEKE.as_bytes()).unwrap();
        sizes.pages.truncate(1);
        sizes.page_count = 1;
        let payload = json!({"renderPreview":true,"previewPage":2});
        let slot = json!({"page":2,"matrix":[1,0,0,1,0,0],"formMatrix":[1,0,0,1,0,0]});
        let report = json!({"pageCount":1,"data":{"preview":{"number":2,"outputCount":3,
            "width":sizes.pages[0].width_points,"height":sizes.pages[0].height_points,"placements":[slot]}}});
        assert_eq!(
            layout_result(&report, &sizes, 4, &payload)
                .unwrap()
                .1
                .unwrap()
                .output_count,
            3
        );
        for (key, value) in [("width", 0), ("number", 1), ("outputCount", 5)] {
            let mut bad = report.clone();
            bad["data"]["preview"][key] = value.into();
            assert!(layout_result(&bad, &sizes, 4, &payload).is_err());
        }
        let mut bad = report.clone();
        bad["data"]["preview"]["placements"][0]["page"] = 5.into();
        assert!(layout_result(&bad, &sizes, 4, &payload).is_err());
        assert!(layout_result(&report, &sizes, 4, &json!("single auto")).is_err());
    }

    #[test]
    fn rejects_a_reply_whose_count_disagrees_with_its_pages() {
        let reply = NOLDEKE.replace(r#""data":{"pageCount":4"#, r#""data":{"pageCount":5"#);
        let error = parse_page_sizes_reply(reply.as_bytes()).unwrap_err();
        assert_eq!(
            error,
            Error::new("protocol", "inconsistent page-size reply")
        );
    }

    #[test]
    fn rejects_invalid_page_numbers_dimensions_and_user_unit() {
        for (label, bad) in [
            (
                "non-sequential pageNumber",
                NOLDEKE.replace(r#""pageNumber":2"#, r#""pageNumber":9"#),
            ),
            (
                "zero width",
                NOLDEKE.replace(r#""widthPoints":672.0"#, r#""widthPoints":0.0"#),
            ),
            (
                "negative height",
                NOLDEKE.replace(r#""heightPoints":1008.0"#, r#""heightPoints":-1.0"#),
            ),
            (
                "zero userUnit",
                NOLDEKE.replace(r#""userUnit":1.0"#, r#""userUnit":0.0"#),
            ),
        ] {
            let error = parse_page_sizes_reply(bad.as_bytes()).unwrap_err();
            assert_eq!(
                error,
                Error::new("protocol", "inconsistent page-size reply"),
                "{label}"
            );
        }
        let error = parse_page_sizes_reply(
            br#"{"type":"error","code":"ENOENT","message":"missing"}"#.as_slice(),
        )
        .unwrap_err();
        assert_eq!(error, Error::new("ENOENT", "missing"));
    }

    #[test]
    fn streams_large_21601_page_reply_directly_into_typed_page_sizes() {
        use std::fmt::Write as _;
        const PAGES: u32 = 21_601;
        let mut reply = String::with_capacity(PAGES as usize * 120);
        reply.push_str(r#"{"type":"progress","completed":0,"total":1}"#);
        reply.push('\n');
        let _ = write!(
            reply,
            r#"{{"type":"result","result":{{"output":null,"kind":"pdf-operation","report":{{"pageCount":0,"bytes":0,"appended":false,"data":{{"pageCount":{PAGES},"pages":["#
        );
        for page in 1..=PAGES {
            if page > 1 {
                reply.push(',');
            }
            let _ = write!(
                reply,
                r#"{{"pageNumber":{page},"xPoints":0.0,"yPoints":0.0,"widthPoints":595.0,"heightPoints":842.0,"rotation":0,"userUnit":1.0}}"#
            );
        }
        reply.push_str("]}}}}}}\n");
        let sizes = parse_page_sizes_reply(reply.as_bytes()).unwrap();
        assert_eq!(sizes.page_count, PAGES);
        assert_eq!(sizes.pages.len(), PAGES as usize);
        assert_eq!(sizes.pages.capacity(), PAGES as usize);
        assert_eq!(sizes.pages[0].page_number, 1);
        assert_eq!(sizes.pages[PAGES as usize - 1].page_number, PAGES);
    }

    #[test]
    fn rejects_an_output_outside_the_scratch() {
        for name in [
            "../escape.pdf",
            "/tmp/escape.pdf",
            "job/../../escape.pdf",
            "",
        ] {
            let reply = format!(
                r#"{{"type":"result","result":{{"output":{},"kind":"pdf-operation","report":{{}}}}}}"#,
                serde_json::to_string(name).unwrap()
            );
            assert_eq!(
                parse_reply(reply.as_bytes(), &mut |_| ())
                    .err()
                    .map(|e| e.code),
                Some("protocol".into()),
                "{name}"
            );
        }
        // Recorded shape: the engine writes each job's output to `<job>/output`.
        let reply = br#"{"type":"result","result":{"output":"9f2c/output","kind":"image-export","report":{}}}"#;
        assert_eq!(
            parse_reply(&reply[..], &mut |_| ())
                .unwrap()
                .output
                .as_deref(),
            Some("9f2c/output")
        );
    }

    fn frame(header: &str, payload: &[u8]) -> Vec<u8> {
        [header.as_bytes(), b"\n", payload].concat()
    }

    fn tile_frame(width: u32, height: u32, bytes: usize, payload: &[u8]) -> Vec<u8> {
        let header = format!(
            r#"{{"type":"tile","generation":3,"width":{width},"height":{height},"reused":true,"partial":false,"missingText":false,"bytes":{bytes}}}"#
        );
        frame(&header, payload)
    }

    #[test]
    fn font_arrivals_do_not_consume_a_request_reply() {
        let mut bytes = br#"{"type":"fonts-changed","generation":4,"bytes":0}
{"type":"released","bytes":0}
"#
        .as_slice();
        let mut fonts = FontEvents::default();
        let waiting = fonts.changed_after(3);
        let neighbour = waiting.clone();
        assert!(waiting.peek().is_none());
        assert!(matches!(
            read_view_reply(&mut bytes, &mut fonts),
            Ok(Reply::Released)
        ));
        use futures::FutureExt;
        assert!(waiting.now_or_never().is_some());
        assert!(neighbour.now_or_never().is_some());
        assert!(fonts.changed_after(3).now_or_never().is_some());
        assert!(fonts.changed_after(4).now_or_never().is_none());
    }

    #[test]
    fn a_partial_tile_is_no_plain_tile() {
        for (partial, missing_text, expected) in [
            (true, false, Flaw::Damaged),
            (false, true, Flaw::MissingText),
            (true, true, Flaw::Damaged),
        ] {
            let header = format!(
                r#"{{"type":"tile","generation":3,"width":1,"height":1,"reused":true,"partial":{partial},"missingText":{missing_text},"bytes":4}}"#
            );
            let bytes = frame(&header, &[7; 4]);
            assert!(matches!(
                read_reply(&mut bytes.as_slice()),
                Ok(Reply::PartialTile(Tile { generation: 3, .. }, flaw)) if flaw == expected
            ));
        }
    }

    #[test]
    fn appearance_acks_carry_only_the_digest() {
        let bytes = frame(r#"{"type":"interned","digest":"abc","bytes":0}"#, &[]);
        assert!(
            matches!(read_reply(&mut bytes.as_slice()), Ok(Reply::Interned(digest)) if digest == "abc")
        );
        let extra = frame(r#"{"type":"interned","digest":"abc","bytes":1}"#, &[0]);
        assert!(read_reply(&mut extra.as_slice()).is_err());
    }

    #[test]
    fn reads_framed_view_replies() {
        let stream = [
            tile_frame(2, 1, 8, &[7; 8]),
            frame(
                r#"{"type":"data","generation":4,"data":{"pageCount":4},"bytes":3}"#,
                b"abc",
            ),
            frame(
                r#"{"type":"error","generation":5,"code":"io","message":"gone","bytes":0}"#,
                b"",
            ),
            frame(r#"{"type":"closed","bytes":0}"#, b""),
        ]
        .concat();
        let mut reader = stream.as_slice();
        let Reply::Tile(tile) = read_reply(&mut reader).unwrap() else {
            panic!("a tile")
        };
        assert_eq!((tile.generation, tile.width, tile.height), (3, 2, 1));
        assert_eq!((tile.reused, tile.pixels), (true, vec![7; 8]));
        let Reply::Data {
            generation,
            data,
            payload,
        } = read_reply(&mut reader).unwrap()
        else {
            panic!("data")
        };
        assert_eq!((generation, payload.as_slice()), (4, &b"abc"[..]));
        assert_eq!(data.unwrap()["pageCount"], 4);
        let Reply::Failed { generation, error } = read_reply(&mut reader).unwrap() else {
            panic!("an engine error")
        };
        assert_eq!((generation, error), (Some(5), Error::new("io", "gone")));
        assert!(matches!(read_reply(&mut reader), Ok(Reply::Closed)));
        assert_eq!(read_reply(&mut reader).unwrap_err().code, "exited");
    }

    #[test]
    fn rejects_a_truncated_payload() {
        let stream = tile_frame(2, 1, 8, &[7; 5]);
        let error = read_reply(&mut stream.as_slice()).unwrap_err();
        assert_eq!(
            error,
            Error::new("protocol", "a reply payload is truncated")
        );
    }

    #[test]
    fn rejects_a_declared_length_the_reply_cannot_have() {
        // One byte more than the tile, a length near the address space, data
        // over the limit and a payload on a reply that has none. No payload
        // is read or allocated for any of them.
        for stream in [
            tile_frame(2, 1, 9, &[7; 9]),
            tile_frame(2, 1, usize::MAX, b""),
            tile_frame(40_000, 1, 160_000, b""),
            tile_frame(4_096, 4_097, 4_096 * 4_097 * 4, b""),
            frame(
                r#"{"type":"data","generation":1,"data":null,"bytes":268435457}"#,
                b"",
            ),
            frame(r#"{"type":"opened","bytes":1}"#, b"x"),
        ] {
            let error = read_reply(&mut stream.as_slice()).unwrap_err();
            assert_eq!(error.code, "protocol", "{error}");
            assert!(error.message.ends_with("payload bytes"), "{error}");
        }
    }

    fn djvu_tile_frame(stride: u32, format: &str, bytes: usize) -> Vec<u8> {
        let header = format!(
            r#"{{"type":"djvu-tile","generation":2,"x":4,"y":6,"width":2,"height":1,"stride":{stride},"format":"{format}","present":true,"counters":{{"epoch":1,"componentReads":3,"decodes":1,"retainedBytes":90}},"bytes":{bytes}}}"#
        );
        frame(&header, &[9; 8][..bytes.min(8)])
    }

    #[test]
    fn reads_djvu_replies() {
        let stream = [
            frame(
                r#"{"type":"opened","djvu":{"epoch":2,"pageCount":2,"docType":"indirect","pages":[{"width":640,"height":480,"dpi":100},null]},"bytes":0}"#,
                b"",
            ),
            djvu_tile_frame(8, "rgba8", 8),
            frame(r#"{"type":"released","bytes":0}"#, b""),
            frame(r#"{"type":"opened","bytes":0}"#, b""),
        ]
        .concat();
        let mut reader = stream.as_slice();
        let Reply::DjvuOpened(document) = read_reply(&mut reader).unwrap() else {
            panic!("a DjVu document")
        };
        assert_eq!((document.epoch, document.page_count), (2, 2));
        assert_eq!(document.pages[0].as_ref().unwrap().dpi, 100);
        assert!(document.pages[1].is_none());
        let Reply::DjvuTile(tile) = read_reply(&mut reader).unwrap() else {
            panic!("a DjVu tile")
        };
        assert_eq!(
            (tile.generation, tile.rect, tile.present),
            (2, [4, 6, 2, 1], true)
        );
        assert_eq!(tile.counters.decodes, 1);
        assert_eq!(tile.pixels, vec![9; 8]);
        assert!(matches!(read_reply(&mut reader), Ok(Reply::Released)));
        assert!(matches!(read_reply(&mut reader), Ok(Reply::Opened)));
    }

    #[test]
    fn rejects_a_djvu_reply_the_engine_cannot_send() {
        for stream in [
            djvu_tile_frame(12, "rgba8", 8),
            djvu_tile_frame(8, "rgb8", 8),
            djvu_tile_frame(8, "rgba8", 7),
        ] {
            let error = read_reply(&mut stream.as_slice()).unwrap_err();
            assert!(error.message.ends_with("payload bytes"), "{error}");
        }
        for document in [
            r#"{"epoch":1,"pageCount":2,"docType":"single","pages":[{"width":1,"height":1,"dpi":1}]}"#,
            r#"{"epoch":1,"pageCount":1,"docType":"single","pages":[{"width":0,"height":1,"dpi":1}]}"#,
        ] {
            let stream = frame(
                &format!(r#"{{"type":"opened","djvu":{document},"bytes":0}}"#),
                b"",
            );
            let error = read_reply(&mut stream.as_slice()).unwrap_err();
            assert_eq!(
                error,
                Error::new("protocol", "inconsistent DjVu page sizes")
            );
        }
    }

    #[test]
    fn only_a_reply_shows_that_the_engine_can_start() {
        for (reply, answers) in [
            (
                r#"{"type":"result","result":{"output":null,"report":{}}}"#,
                true,
            ),
            (
                r#"{"type":"error","code":"corrupt-xref","message":"broken"}"#,
                true,
            ),
            ("", false),
            ("Segmentation fault", false),
        ] {
            let result = parse_reply(reply.as_bytes(), &mut |_| ());
            assert_eq!(is_answer(&result), answers, "{reply}");
        }
    }

    #[test]
    fn reports_an_engine_error() {
        let reply = br#"{"type":"error","code":"ENOENT","message":"missing"}"#;
        let error = parse_reply(&reply[..], &mut |_| ()).err().unwrap();
        assert_eq!(error, Error::new("ENOENT", "missing"));
    }

    #[test]
    fn parent_memory_ceiling_limits_the_engine_request() {
        let budget = job_budget_for(16, Some(24 << 30), Some(2 << 30), 2);
        assert_eq!(budget.memory_mb, 1024);
        let tiny = job_budget_for(4, Some(1 << 30), Some(128 << 20), 1);
        assert_eq!(tiny.memory_mb, 128);
    }

    #[test]
    fn job_run_request_carries_cores_and_memory_mb_divided_by_concurrency() {
        let single = job_budget_for(8, Some(8 * 1024 * 1024 * 1024), None, 1);
        assert_eq!(single.cores, 8);
        assert_eq!(single.memory_mb, 8192);

        let shared = job_budget_for(8, Some(8 * 1024 * 1024 * 1024), None, 2);
        assert_eq!(shared.cores, 4);
        assert_eq!(shared.memory_mb, 4096);

        let clamped = job_budget_for(1, Some(256 * 1024 * 1024), None, 4);
        assert_eq!(clamped.cores, 1);
        assert_eq!(clamped.memory_mb, 512);

        let payload = build_run_request(
            &[Path::new("/tmp/a.pdf")],
            Path::new("/tmp/scratch"),
            &json!({"kind": "ocr", "options": {}}),
            shared,
        )
        .unwrap();
        assert_eq!(payload["cores"], 4);
        assert_eq!(payload["memoryMb"], 4096);
    }

    #[test]
    fn job_budget_workers_matches_engine_formula() {
        for (cores, memory_mb, expected) in [
            (1, 4096, 1),
            (4, 4096, 4),
            (8, 1024, 2),
            (8, 512, 1),
            (64, 16384, 16),
            (0, 4096, 1),
            (8, 128, 1),
        ] {
            assert_eq!(
                JobBudget { cores, memory_mb }.workers(),
                expected,
                "cores={cores} memory_mb={memory_mb}"
            );
        }
    }

    #[test]
    fn view_and_interactive_jobs_keep_normal_priority_while_background_jobs_lower_priority() {
        use crate::ledger::resources::Resources;
        use crate::shell::settings::PerformanceMode;
        const GIB: u64 = 1 << 30;

        let view = crate::windows_job::LaunchOptions::default();
        assert!(!view.below_normal_priority);

        let weak = Resources::for_test(2, Some(4 * GIB), PerformanceMode::Auto);
        let low_mode = Resources::for_test(16, Some(32 * GIB), PerformanceMode::Low);
        let strong = Resources::for_test(16, Some(32 * GIB), PerformanceMode::Auto);

        for host in [weak, low_mode, strong] {
            assert!(
                launch_options_for_job_on(&json!({"kind":"ocr-scan-language"}), host)
                    .below_normal_priority
            );
        }

        // Interactive jobs stay at normal priority even on weak hosts.
        for job in [
            json!({"kind": "search", "options": {}}),
            json!({"kind": "pdf-operation", "options": {"operation": "save"}}),
            json!({"kind": "scan-convert", "options": {"preview": 1}}),
            json!({"kind": "scan-convert", "options": {"calibrate": true}}),
            json!({"kind": "ocr", "options": {"selectOnly": true}}),
            json!({"kind": "image-export", "options": {"print": true}}),
            json!({"kind": "fingerprint"}),
        ] {
            for host in [weak, low_mode, strong] {
                let options = launch_options_for_job_on(&job, host);
                assert!(
                    !options.below_normal_priority,
                    "interactive job must stay at normal priority: {job}"
                );
            }
        }

        // Background batch jobs lower priority only by the static weak host tier.
        for job in [
            json!({"kind": "ocr", "options": {}}),
            json!({"kind": "scan-detect", "options": {}}),
            json!({"kind": "scan-convert", "options": {}}),
            json!({"kind": "optimize", "options": {}}),
            json!({"kind": "djvu-to-pdf", "options": {}}),
            json!({"kind": "images-to-pdf", "options": {}}),
        ] {
            for (host, label) in [(weak, "weak host"), (low_mode, "Low performance mode")] {
                let options = launch_options_for_job_on(&job, host);
                assert!(
                    options.below_normal_priority,
                    "background job must lower priority on {label}: {job}"
                );
            }

            let strong_options = launch_options_for_job_on(&job, strong);
            assert!(
                !strong_options.below_normal_priority,
                "strong host must keep normal priority for background job: {job}"
            );
        }
    }

    #[test]
    fn windows_launcher_args_keep_020_contract_for_view_and_add_priority_for_background() {
        let view_args = crate::windows_job::format_args(
            r"\\.\pipe\evb-test",
            Path::new(r"C:\EVB\evb-engine.exe"),
            ["view"],
            crate::windows_job::LaunchOptions::default(),
        );
        let view_strs: Vec<String> = view_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            view_strs,
            vec![
                r"\\.\pipe\evb-test",
                "1",
                "--",
                r"C:\EVB\evb-engine.exe",
                "view"
            ]
        );

        let args = crate::windows_job::format_args(
            r"\\.\pipe\evb-test",
            Path::new(r"C:\EVB\evb-engine.exe"),
            ["run"],
            crate::windows_job::LaunchOptions {
                below_normal_priority: true,
            },
        );
        let strs: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            strs,
            vec![
                r"\\.\pipe\evb-test",
                "1",
                "--below-normal-priority",
                "--",
                r"C:\EVB\evb-engine.exe",
                "run"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_helper_spawn_keeps_normal_priority_for_view_and_lowers_for_background() {
        let parent_nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let mut view = Engine::spawn_with_options(
            Path::new("/bin/sleep"),
            "5",
            crate::windows_job::LaunchOptions::default(),
        )
        .expect("spawn view sleep helper");
        let view_nice =
            unsafe { libc::getpriority(libc::PRIO_PROCESS, view.child.id() as libc::id_t) };
        let _ = view.kill();
        assert_eq!(
            view_nice, parent_nice,
            "evb-engine view must stay at parent nice ({parent_nice}), got {view_nice}"
        );

        let mut helper = Engine::spawn_with_options(
            Path::new("/bin/sleep"),
            "5",
            crate::windows_job::LaunchOptions {
                below_normal_priority: true,
            },
        )
        .expect("spawn background sleep helper");
        let child_pid = helper.child.id() as libc::id_t;
        let child_nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, child_pid) };
        helper.finish(Duration::from_secs(10), &|| true).unwrap();
        assert!(!helper.child.try_wait().unwrap().unwrap().success());
        let expected_min = (parent_nice + 5).min(19);
        assert!(
            child_nice >= expected_min,
            "expected helper nice >= {expected_min} (parent {parent_nice}), got {child_nice}"
        );
    }
}

#[test]
fn cr2_catalog_reply_reads_deep_existing_outlines_without_changing_other_jobs() {
    for depth in [64, 80, 256] {
        let mut items = vec![];
        for i in (0..depth).rev() {
            items = vec![json!({"title":format!("Level {i}"),"items":items})];
        }
        let report = json!({"data":{"bookmarks":items}});
        let message =
            serde_json::to_vec(&json!({"type":"result","result":{"output":null,"report":report}}))
                .unwrap();
        let job = json!({"kind":"pdf-operation","options":{"operation":"readCatalog"}});
        assert!(catalog_job(&job));
        assert!(!catalog_job(
            &json!({"kind":"pdf-operation","options":{"operation":"readOpeningCatalog"}})
        ));
        let actual = parse_job_reply::<Value>(std::io::Cursor::new(message), &mut |_| (), true)
            .unwrap()
            .report;
        let mut items = actual["data"]["bookmarks"].as_array().unwrap();
        for _ in 0..depth {
            assert_eq!(items.len(), 1);
            items = items[0]["items"].as_array().unwrap();
        }
        assert!(items.is_empty());
    }
}
