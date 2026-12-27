//! Document search (M16, section 8.1): the index and its queries for one
//! open document revision, as Electron's `searchIndex.ts` runs them.
//!
//! A worker thread owns the document's index. It reads the page text the
//! way Electron does (`text.rs` for PDF, DjVu zones joined by line), writes
//! the page records the `search` engine job reads, builds the index once and
//! answers each query with a `lookup` over it, one bounded result window at
//! a time. The index lives in scratch the worker owns: closing the document
//! drops the worker, which stops any engine it runs and removes the scratch.
//! A newer query cancels the same view’s running build or lookup.
#[cfg(test)]
mod tests;
pub mod text;
pub(crate) mod visual;

use crate::{
    application::grant::Grant,
    djvu,
    engine::{self, Error, Reply, RunEvent, RunProcess, Scratch},
    worker,
};
use futures::channel::mpsc as channel;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use text::{Content, PageText, ViewBox};

/// `SEARCH_RESULT_LIMIT` and `SEARCH_EXCERPT_CONTEXT_CHARS`.
pub const RESULT_LIMIT: usize = 500;
const CONTEXT_CHARS: usize = 56;
/// `SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes`.
const MAX_TOTAL_TEXT_BYTES: usize = 256 << 20;
/// `SEARCH_QUERY_MAX_LENGTH` and `SEARCH_REGEX_QUERY_MAX_LENGTH`, in UTF-16.
const MAX_QUERY: usize = 2048;
const MAX_REGEX_QUERY: usize = 512;
/// Electron reads the first eight pages alone so that early matches show,
/// then ramps batch size to avoid per-subprocess PDF re-open overhead.
const FIRST_BATCH: usize = 8;
const SECOND_BATCH: usize = 256;
const MAX_BATCH: usize = 1024;
/// Minimum pages per worker before fanning a PDF wave out across more workers.
const MIN_PARALLEL_BATCH: u32 = 32;
/// Bounded in-flight `page-text` requests for DjVu whole-book search.
const DJVU_PIPELINE: usize = 16;
const PROGRESS_STRIDE: u32 = 64;
const RECORD_WRITER_CAPACITY: usize = 64 * 1024;
const DJVU_TIMEOUT: Duration = Duration::from_secs(120);

fn pdf_batch_size(batch_index: usize, following: bool) -> u32 {
    match batch_index {
        0 => FIRST_BATCH as u32,
        _ if !following => MAX_BATCH as u32,
        1 | 2 => SECOND_BATCH as u32,
        3 => (SECOND_BATCH * 2) as u32,
        _ => MAX_BATCH as u32,
    }
}

/// Plans the next PDF search extraction wave. Batch 0 stays a single small
/// batch (`FIRST_BATCH`) for immediate provisional hits; later waves take the
/// same total page budget from `pdf_batch_size` and divide it evenly across up
/// to `max_wave` workers so no straggler worker holds the wave open.
fn plan_pdf_wave(
    next: u32,
    effective_pages: u32,
    batch_index: &mut usize,
    max_wave: usize,
    following: bool,
) -> Vec<Vec<u32>> {
    if next > effective_pages {
        return Vec::new();
    }
    let remaining = effective_pages - next + 1;
    if *batch_index == 0 {
        let size = pdf_batch_size(0, following).min(remaining);
        *batch_index += 1;
        return vec![(next..next + size).collect()];
    }
    let wave_slots = max_wave.max(1);
    let mut budget = 0u32;
    for _ in 0..wave_slots {
        budget = budget.saturating_add(pdf_batch_size(*batch_index, following));
        *batch_index += 1;
    }
    let wave_pages = remaining.min(budget);
    let workers = if wave_pages <= MIN_PARALLEL_BATCH {
        1
    } else {
        (wave_pages as usize)
            .div_ceil(MIN_PARALLEL_BATCH as usize)
            .min(wave_slots)
    };
    let base = (wave_pages as usize) / workers;
    let extra = (wave_pages as usize) % workers;
    let mut batches = Vec::with_capacity(workers);
    let mut cursor = next;
    for slot in 0..workers {
        let len = (base + usize::from(slot < extra)) as u32;
        batches.push((cursor..cursor + len).collect());
        cursor += len;
    }
    batches
}

/// Drives bounded in-flight DjVu `page-text` requests in strict page order,
/// skipping unavailable pages and stopping immediately on cancellation or stop.
fn pipeline_djvu_pages(
    total: u32,
    depth: usize,
    mut is_available: impl FnMut(u32) -> bool,
    mut cancelled: impl FnMut() -> bool,
    mut send: impl FnMut(u32) -> Result<(), Error>,
    mut recv: impl FnMut(u32) -> Result<PageText, Error>,
    mut on_page: impl FnMut(u32, PageText) -> Result<bool, Error>,
) -> (Result<u32, Error>, bool) {
    let depth = depth.max(1);
    let mut next_to_send = 1u32;
    let mut in_flight = VecDeque::with_capacity(depth);
    let mut result = Ok(total);

    for page in 1..=total {
        if cancelled() {
            result = Err(Error::new("cancelled", "search cancelled"));
            break;
        }
        while in_flight.len() < depth && next_to_send <= total {
            let candidate = next_to_send;
            next_to_send += 1;
            if is_available(candidate) {
                if let Err(error) = send(candidate) {
                    result = Err(error);
                    break;
                }
                in_flight.push_back(candidate);
            }
        }
        if result.is_err() {
            break;
        }
        let text = if !is_available(page) {
            PageText::Unavailable
        } else {
            let queued = in_flight.pop_front();
            debug_assert_eq!(queued, Some(page));
            match recv(page) {
                Ok(text) => text,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        };
        match on_page(page, text) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => {
                result = Err(error);
                break;
            }
        }
    }
    (result, !in_flight.is_empty())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub match_case: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

impl Query {
    pub fn limit(&self) -> usize {
        if self.use_regex {
            MAX_REGEX_QUERY
        } else {
            MAX_QUERY
        }
    }

    /// `getDocumentSearchQueryError` validates the resolved query before
    /// starting a search. Return catalogue keys, never parser diagnostics.
    pub fn admissible(&self) -> Result<(), &'static str> {
        if self.text.encode_utf16().count() > self.limit() {
            return Err("searchResults.queryTooLong");
        }
        if self.use_regex {
            let expression =
                regex_syntax::parse(&self.text).map_err(|_| "searchResults.invalidRegex")?;
            if nested_repeat(&expression, false) {
                return Err("searchResults.regexTooComplex");
            }
        }
        Ok(())
    }
}

/// Stable refuses nested unbounded repetition such as `(a+)+`.
fn nested_repeat(expression: &regex_syntax::hir::Hir, repeated: bool) -> bool {
    use regex_syntax::hir::HirKind;
    let unbounded = matches!(expression.kind(), HirKind::Repetition(r) if r.max.is_none());
    (repeated && unbounded)
        || expression
            .kind()
            .subs()
            .iter()
            .any(|part| nested_repeat(part, repeated || unbounded))
}

/// Where a result window starts: an ordinal, or the last full window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offset {
    At(usize),
    Last,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    pub prefix: bool,
    pub suffix: bool,
    pub before: String,
    #[serde(rename = "match")]
    pub matched: String,
    pub after: String,
}

/// One match, as the engine's `SearchMatch` reports it.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub page_number: u32,
    pub page_match_index: usize,
    /// The match's ordinal in the whole document.
    pub match_index: usize,
    /// UTF-16 offsets in the page's indexed text.
    pub start_offset: usize,
    pub end_offset: usize,
    pub excerpt: Excerpt,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub results: Vec<Hit>,
    /// A match exists past this window.
    pub truncated: bool,
    pub page_count: u32,
    /// What the index holds of the document. Provisional matches have none.
    #[serde(default)]
    pub coverage: Option<Coverage>,
}

/// The engine's account of what an index could not take.
#[derive(Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub page_count: u32,
    pub pages_scanned: u32,
    #[serde(default)]
    pub pages_written: u32,
    /// The document's text passed the index's total size limit.
    pub truncated: bool,
    /// Some page's text could not be read.
    #[serde(default)]
    pub incomplete_text: bool,
    #[serde(default)]
    pub missing_text_page_sample: Vec<u32>,
    /// Every page was read, and none has any text. The worker knows it, not the engine.
    #[serde(skip)]
    pub wordless: bool,
}

/// What the worker tells its document's views.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Pages whose text the index already holds.
    Progress {
        scanned: u32,
        total: u32,
    },
    Results {
        generation: u64,
        window: Window,
        /// Time from the request to its answer.
        elapsed: Duration,
        /// Matches in the pages read so far while the index is built; the
        /// indexed answer replaces them.
        provisional: bool,
    },
    Placed {
        window: u64,
        page: u32,
        ranges: visual::Ranges,
    },
    Failed {
        generation: u64,
        message: Error,
    },
}

pub struct Request {
    pub generation: u64,
    pub query: Query,
    pub offset: Offset,
}

/// What the worker reads.
#[derive(Clone)]
pub enum Source {
    Pdf {
        grant: Grant,
        pages: u32,
    },
    Djvu {
        grant: Grant,
        revision: String,
        components: Arc<[(engine::ComponentGrant, String)]>,
    },
}

/// One index for the current working revision. Only its worker touches the
/// index files. Each view receives and cancels only its own requests.
#[derive(Default)]
pub struct Pool {
    current: Option<(String, mpsc::Sender<Work>)>,
}

type Subscription = (Search, channel::UnboundedReceiver<Event>);

impl Pool {
    /// Drops the cached index worker thread and its temporary scratch directory.
    pub fn clear(&mut self) {
        self.current = None;
    }

    #[cfg(test)]
    pub fn has_worker(&self) -> bool {
        self.current.is_some()
    }

    /// Stand in for the index thread so a view test can observe each
    /// submitted job until it is cancelled, without running an engine.
    #[cfg(test)]
    pub fn observe_requests(
        &mut self,
        revision: &str,
    ) -> impl Fn() -> Option<Arc<AtomicBool>> + use<> {
        let (requests, inbox) = mpsc::channel();
        self.current = Some((revision.to_owned(), requests));
        move || inbox.try_recv().ok().map(|work| work.stop)
    }

    pub fn subscribe(&mut self, source: Source, revision: &str) -> Result<Subscription, Error> {
        self.connect(source, revision, engine::engine_path()?)
    }

    fn connect(
        &mut self,
        source: Source,
        revision: &str,
        engine: PathBuf,
    ) -> Result<Subscription, Error> {
        if let Some((indexed, sender)) = &self.current
            && indexed == revision
        {
            return Ok(Search::attach(sender.clone()));
        }
        // Non-ignored tests have no engine unless they stand in with `observe_requests`;
        // spawning an unmanaged `evb-search` thread lets a late `Event::Failed` wake a
        // GPUI `TestScheduler` after `end_test()` and abort via `Checked::drop`.
        #[cfg(test)]
        if engine.file_name() == Some(std::ffi::OsStr::new(engine::NO_TEST_ENGINE)) {
            return Err(Error::new(
                "engine",
                "search engine is unavailable in non-ignored tests",
            ));
        }
        let (requests, inbox) = mpsc::channel();
        let index = Index {
            source,
            revision: format!("text-10:rev:{revision}"),
            scratch: Scratch::create()?,
            engine,
            next_output: AtomicU64::new(0),
        };
        thread::Builder::new()
            .name("evb-search".into())
            .spawn(move || index.run(inbox))?;
        self.current = Some((revision.to_owned(), requests.clone()));
        Ok(Search::attach(requests))
    }
}

/// A view's subscription. A window step can supersede an earlier step in
/// the very same query generation, so cancellation belongs to each request.
pub struct Search {
    requests: mpsc::Sender<Work>,
    events: channel::UnboundedSender<Event>,
    active: std::cell::Cell<Option<Arc<AtomicBool>>>,
}

impl Search {
    pub fn start(source: Source, revision: &str) -> Result<Subscription, Error> {
        Pool::default().subscribe(source, revision)
    }

    fn attach(requests: mpsc::Sender<Work>) -> Subscription {
        let (events, receiver) = channel::unbounded();
        (
            Self {
                requests,
                events,
                active: Default::default(),
            },
            receiver,
        )
    }

    pub fn query(&self, request: Request) {
        self.send(Some(request));
    }

    pub fn warm(&self) {
        self.send(None);
    }

    fn send(&self, request: Option<Request>) {
        self.cancel();
        let stop = Arc::new(AtomicBool::new(false));
        self.active.set(Some(stop.clone()));
        let _ = self.requests.send(Work {
            request,
            placed: None,
            stop,
            events: self.events.clone(),
        });
    }

    pub fn cancel(&self) {
        if let Some(stop) = self.active.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct Work {
    /// A warm-up has no query to look up.
    request: Option<Request>,
    placed: Option<visual::Placement>,
    stop: Arc<AtomicBool>,
    events: channel::UnboundedSender<Event>,
}

struct Index {
    source: Source,
    revision: String,
    scratch: Scratch,
    engine: PathBuf,
    next_output: AtomicU64,
}

struct Worker<'a> {
    index: &'a Index,
    work: &'a Work,
}

/// Oversized pages are skipped. Only the total text budget ends the index.
fn budgeted(text: PageText, total_bytes: &mut usize) -> PageText {
    match text {
        PageText::Text { text, .. } if text.len() > text::MAX_PAGE_TEXT_BYTES => {
            PageText::Unavailable
        }
        PageText::Text { text, .. } if *total_bytes + text.len() > MAX_TOTAL_TEXT_BYTES => {
            PageText::OverBudget
        }
        PageText::Text { text, incomplete } => {
            *total_bytes += text.len();
            PageText::Text { text, incomplete }
        }
        other => other,
    }
}

/// The page records of an index being built.
struct Records {
    file: BufWriter<File>,
    /// No page written so far has text or may have some that could not be read.
    wordless: bool,
}

impl Records {
    fn write(&mut self, page: u32, text: &PageText) -> io::Result<()> {
        self.wordless &=
            matches!(text, PageText::Text { text, incomplete: false } if text.trim().is_empty());
        write_record(&mut self.file, page, text)
    }
}

/// Writes one `encodePdfSearchPageRecord` frame directly into a buffered writer.
fn write_record(writer: &mut impl Write, page: u32, text: &PageText) -> io::Result<()> {
    let (flags, bytes): (u32, &[u8]) = match text {
        PageText::Text { text, incomplete } => (if *incomplete { 2 } else { 0 }, text.as_bytes()),
        PageText::Unavailable => (2, b""),
        PageText::OverBudget => (1, b""),
    };
    let mut header = [0u8; 12];
    header[0..4].copy_from_slice(&page.to_le_bytes());
    header[4..8].copy_from_slice(&flags.to_le_bytes());
    header[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(bytes)
}

/// Extracts `wanted` pages in one or more `search text` chunks so a large batch
/// that hits the engine's 16 MiB per-job output cap continues cleanly on the
/// remaining pages rather than truncating the document.
fn collect_chunked_pages<F>(
    wanted: &[u32],
    mut fetch: F,
) -> Result<(HashMap<u32, PageText>, Option<u32>), Error>
where
    F: FnMut(&[u32]) -> Result<(Vec<(u32, PageText)>, Option<u32>), Error>,
{
    let mut texts = HashMap::with_capacity(wanted.len());
    let mut remaining: Vec<u32> = wanted.to_vec();
    let mut reported_page_count: Option<u32> = None;
    while !remaining.is_empty() {
        let (chunk, page_count) = fetch(&remaining)?;
        if let Some(count) = page_count {
            reported_page_count = Some(reported_page_count.map_or(count, |prev| prev.min(count)));
        }
        let before = texts.len();
        for (number, text) in chunk {
            texts.insert(number, text);
        }
        if texts.len() == before {
            break;
        }
        let limit = reported_page_count.unwrap_or(u32::MAX);
        remaining.retain(|page| *page <= limit && !texts.contains_key(page));
    }
    Ok((texts, reported_page_count))
}

/// One OCR visibility entry, for Electron's pure EVB OCR substitution.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Visibility {
    page_number: u32,
    evb_ocr_layer: bool,
    painted_text: bool,
    hidden_text: bool,
    uncertain: Option<String>,
    unsupported: Option<String>,
    evb_ocr_lines: Option<Vec<OcrLine>>,
}

#[derive(Deserialize)]
struct OcrLine {
    text: String,
}

impl Visibility {
    /// `isPureEvbOcrVisibility` with decoded lines.
    fn pure_lines(&self) -> Option<&[OcrLine]> {
        (self.evb_ocr_layer
            && !self.painted_text
            && !self.hidden_text
            && self.uncertain.is_none()
            && self.unsupported.is_none())
        .then_some(self.evb_ocr_lines.as_deref())
        .flatten()
    }
}

/// `resolvePdfPageCropStatus` from the page-size sidecar: only a page whose
/// effective crop equals its media box is uncropped.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarPage {
    page_number: u32,
    media_x_points: Option<f64>,
    media_y_points: Option<f64>,
    media_width_points: Option<f64>,
    media_height_points: Option<f64>,
    crop_x_points: Option<f64>,
    crop_y_points: Option<f64>,
    crop_width_points: Option<f64>,
    crop_height_points: Option<f64>,
}

impl SidecarPage {
    fn uncropped(&self) -> bool {
        let (Some(mx), Some(my), Some(mw), Some(mh)) = (
            self.media_x_points,
            self.media_y_points,
            self.media_width_points,
            self.media_height_points,
        ) else {
            return false;
        };
        if ![mx, my, mw, mh].iter().all(|v| v.is_finite()) || mw <= 0.0 || mh <= 0.0 {
            return false;
        }
        let crop = [
            self.crop_x_points,
            self.crop_y_points,
            self.crop_width_points,
            self.crop_height_points,
        ];
        if crop.iter().all(Option::is_none) {
            return true;
        }
        let [Some(cx), Some(cy), Some(cw), Some(ch)] = crop else {
            return false;
        };
        if ![cx, cy, cw, ch].iter().all(|v| v.is_finite()) {
            return false;
        }
        let (x0, y0, x1, y1) = (
            mx.max(cx),
            my.max(cy),
            (mx + mw).min(cx + cw),
            (my + mh).min(cy + ch),
        );
        x1 > x0 && y1 > y0 && x0 == mx && y0 == my && x1 == mx + mw && y1 == my + mh
    }
}

/// The first window of a literal query over the pages read so far, as
/// Electron's `followProvisionalMatches` shows it while the index is built.
struct Follow<'a> {
    request: &'a Request,
    started: Instant,
    /// Bytes of the page records already searched.
    searched: u64,
    results: Vec<Hit>,
    finished: bool,
}

impl Index {
    // A cold tab can outlive the file at its path. Check the original
    // reader's handle and the path, even for a cached index.
    fn check_source(&self) -> Result<(), Error> {
        match &self.source {
            Source::Pdf { grant, .. } => grant.recheck(),
            Source::Djvu {
                grant, components, ..
            } => djvu::recheck(grant, components),
        }
    }

    fn run(self, inbox: mpsc::Receiver<Work>) {
        let mut index: Option<(PathBuf, bool)> = None;
        for work in inbox {
            let worker = Worker {
                index: &self,
                work: &work,
            };
            if worker.cancelled() {
                continue;
            }
            if let Some(placed) = &work.placed {
                let ranges = worker.place(placed).unwrap_or_default();
                if !worker.cancelled() {
                    let _ = work.events.unbounded_send(Event::Placed {
                        window: placed.window,
                        page: placed.hits[0].page_number,
                        ranges,
                    });
                }
                continue;
            }
            let started = Instant::now();
            // Something that cleans the temp folder took the index of a file left open: read again.
            if index.as_ref().is_some_and(|(path, _)| !path.exists()) {
                index = None;
            }
            if index.is_none() {
                let mut follow = work
                    .request
                    .as_ref()
                    .filter(|r| !r.query.use_regex && r.offset == Offset::At(0))
                    .map(|request| Follow {
                        request,
                        started,
                        searched: 0,
                        results: Vec::new(),
                        finished: false,
                    });
                match worker.build(&mut follow) {
                    Ok(built) => index = Some(built),
                    Err(error) => {
                        if let Some(request) = &work.request
                            && !worker.cancelled()
                        {
                            let _ = work.events.unbounded_send(Event::Failed {
                                generation: request.generation,
                                message: error,
                            });
                        }
                        continue;
                    }
                }
            }
            let (Some(request), Some((index, wordless))) = (&work.request, &index) else {
                continue;
            };
            let generation = request.generation;
            let answer = self
                .check_source()
                .and_then(|()| worker.lookup(index, request))
                .and_then(|window| {
                    self.check_source()?;
                    Ok(window)
                });
            if worker.cancelled() {
                continue;
            }
            let event = match answer {
                Ok(mut window) => {
                    if let Some(coverage) = &mut window.coverage {
                        coverage.wordless = *wordless;
                    }
                    Event::Results {
                        generation,
                        window,
                        elapsed: started.elapsed(),
                        provisional: false,
                    }
                }
                Err(error) => Event::Failed {
                    generation,
                    message: error,
                },
            };
            let _ = work.events.unbounded_send(event);
        }
    }
}

type ExtractedBatch = (HashMap<u32, PageText>, HashMap<u32, PageText>, Option<u32>);

impl Worker<'_> {
    fn cancelled(&self) -> bool {
        self.work.stop.load(Ordering::Relaxed)
    }

    /// The same poll that handles close also stops a superseded lookup or build.
    fn job(
        &self,
        inputs: &[&Path],
        job: Value,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<engine::JobResult, Error> {
        if self.cancelled() {
            return Err(Error::new("cancelled", "search cancelled"));
        }
        let scratch = Scratch::create()?;
        let (sender, events) = mpsc::channel();
        let process = RunProcess::spawn(
            &self.index.engine,
            inputs,
            scratch.path(),
            &job,
            move |event| {
                let _ = sender.send(event);
            },
        )?;
        let result = loop {
            if self.cancelled() {
                process.kill()?;
                return Err(Error::new("cancelled", "search cancelled"));
            }
            match events.recv_timeout(Duration::from_millis(50)) {
                Ok(RunEvent::Progress(update)) => progress(update.completed, update.total),
                Ok(RunEvent::Finished(result)) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(Error::new("exited", "the engine ended without a reply"));
                }
            }
        };
        match &result {
            Ok(_) => process.finish(engine::RUN_EXIT_TIMEOUT)?,
            Err(_) => process.kill()?,
        }
        let mut result = result?;
        // Keep a named output past the job scratch with a unique prefix so
        // parallel extraction workers never collide on the same output name.
        if let Some(name) = result.output.take() {
            let seq = self.index.next_output.fetch_add(1, Ordering::Relaxed);
            let kept = self
                .index
                .scratch
                .path()
                .join(format!("out-{seq}-{}", name.replace('/', "-")));
            fs::rename(scratch.path().join(&name), &kept)?;
            result.output = Some(kept.to_string_lossy().into_owned());
        }
        Ok(result)
    }

    fn progress(&self, scanned: u32, total: u32) {
        let _ = self
            .work
            .events
            .unbounded_send(Event::Progress { scanned, total });
    }

    /// Searches the page records written since the last pass (`pages` op)
    /// and reports the first window so far, until a match past it exists.
    fn follow(
        &self,
        follow: &mut Option<Follow>,
        records: &Path,
        file: &mut Records,
    ) -> Result<(), Error> {
        let Some(follow) = follow.as_mut().filter(|f| !f.finished) else {
            return Ok(());
        };
        file.file.flush()?;
        let committed = file.file.stream_position()?;
        if committed <= follow.searched {
            return Ok(());
        }
        let remaining = RESULT_LIMIT.saturating_sub(follow.results.len());
        let probing = remaining == 0;
        let result = self.job(
            &[records],
            json!({"kind": "search", "options": {"op": "pages", "revision": self.index.revision,
                "offset": follow.searched, "length": committed - follow.searched,
                "query": {"query": follow.request.query.text,
                    "limit": if probing { 1 } else { remaining }, "contextChars": CONTEXT_CHARS,
                    "resultOffset": 0, "matchCase": follow.request.query.match_case,
                    "wholeWord": follow.request.query.whole_word, "useRegex": false,
                    "pages": null}}}),
            &mut |_, _| {},
        );
        self.index.check_source()?;
        follow.searched = committed;
        // A failure only ends the provisional matches: the index answers.
        let Ok(result) = result else {
            follow.finished = true;
            return Ok(());
        };
        let Ok(window) = serde_json::from_value::<Window>(result.report["value"].clone()) else {
            follow.finished = true;
            return Ok(());
        };
        let more = !window.results.is_empty() || window.truncated;
        if probing {
            if more {
                follow.finished = true;
                self.provisional(follow, true);
            }
            return Ok(());
        }
        let base = follow.results.len();
        follow
            .results
            .extend(window.results.into_iter().map(|mut hit| {
                hit.match_index += base;
                hit
            }));
        // Only a pass that adds matches, or finds one past the window, reports.
        if more {
            self.provisional(follow, window.truncated);
        }
        // The window holds the first matches in page order: once a match
        // past it exists, later pages cannot change it.
        follow.finished |= window.truncated;
        Ok(())
    }

    fn provisional(&self, follow: &Follow, truncated: bool) {
        let _ = self.work.events.unbounded_send(Event::Results {
            generation: follow.request.generation,
            window: Window {
                results: follow.results.clone(),
                truncated,
                page_count: 0,
                coverage: None,
            },
            elapsed: follow.started.elapsed(),
            provisional: true,
        });
    }

    /// The index, and whether no page of the document has text.
    fn build(&self, follow: &mut Option<Follow>) -> Result<(PathBuf, bool), Error> {
        self.index.check_source()?;
        let folder = self.index.scratch.path();
        if !folder.is_dir() {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(folder)?;
        }
        let records = folder.join("pages");
        let raw_file = File::options()
            // A cancelled build may have left a prefix in this index's private scratch.
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&records)?;
        let mut file = Records {
            file: BufWriter::with_capacity(RECORD_WRITER_CAPACITY, raw_file),
            wordless: true,
        };
        let page_count = match &self.index.source {
            Source::Pdf { grant, pages } => {
                self.read_pdf(&grant.path, *pages, &mut file, &records, follow)?;
                Some(*pages)
            }
            // Coverage counts the whole document, also when the index ends early.
            Source::Djvu {
                grant,
                revision,
                components,
            } => Some(self.read_djvu(grant, revision, components, &mut file, &records, follow)?),
        };
        file.file.flush()?;
        let wordless = file.wordless;
        drop(file);
        let result = self.job(
            &[&records],
            json!({"kind": "search", "options": {"op": "index", "revision": self.index.revision,
                "pageCount": page_count}}),
            &mut |_, _| {},
        )?;
        if result.report["op"] != "coverage" {
            return Err(Error::new("protocol", "missing search index coverage"));
        }
        let output = result
            .output
            .ok_or_else(|| Error::new("protocol", "the index job wrote no index"))?;
        let index = self.index.scratch.path().join("index");
        fs::rename(output, &index)?;
        fs::remove_file(&records)?;
        Ok((index, wordless))
    }

    /// Extracts one batch of PDF pages (`ocrTextVisibility` + chunked `search:text`).
    fn extract_pdf_batch(
        &self,
        path: &Path,
        batch: &[u32],
        sidecar: &std::sync::Mutex<Option<HashMap<u32, bool>>>,
    ) -> Result<ExtractedBatch, Error> {
        let decoded =
            self.ocr_substitutions_with_payload(path, batch, "evb-ocr-text-only", sidecar);
        let wanted: Vec<u32> = batch
            .iter()
            .copied()
            .filter(|p| !decoded.contains_key(p))
            .collect();
        let (texts, reported_count) = if wanted.is_empty() {
            (HashMap::new(), None)
        } else {
            collect_chunked_pages(&wanted, |chunk_pages| {
                let result = self.job(
                    &[path],
                    json!({"kind": "search", "options": {"op": "text", "purpose": "visible-search",
                        "pages": chunk_pages}}),
                    &mut |_, _| {},
                )?;
                let page_count = result.report["value"]
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok());
                let output = result
                    .output
                    .ok_or_else(|| Error::new("protocol", "the text job wrote no pages"))?;
                let mut parsed = Vec::with_capacity(chunk_pages.len());
                for line in BufReader::new(File::open(&output)?).split(b'\n') {
                    parsed.push(pdf_line(&line?)?);
                }
                fs::remove_file(output)?;
                Ok((parsed, page_count))
            })?
        };
        Ok((decoded, texts, reported_count))
    }

    /// Electron's `streamPdfPageTexts` with the `visible-search` purpose.
    /// Runs the first small batch immediately for early provisional matches,
    /// then fans out subsequent batches across bounded parallel workers.
    fn read_pdf(
        &self,
        path: &Path,
        pages: u32,
        file: &mut Records,
        records: &Path,
        follow: &mut Option<Follow>,
    ) -> Result<(), Error> {
        let mut total_bytes = 0usize;
        let sidecar = std::sync::Mutex::new(None);
        let mut effective_pages = pages;
        let mut next = 1u32;
        let mut batch_index = 0usize;
        let max_wave = thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, 4);
        while next <= effective_pages {
            let following = follow.as_ref().is_some_and(|f| !f.finished);
            let wave_batches =
                plan_pdf_wave(next, effective_pages, &mut batch_index, max_wave, following);
            next = wave_batches
                .last()
                .and_then(|batch| batch.last())
                .map_or(effective_pages.saturating_add(1), |last| last + 1);
            let wave_results: Vec<Result<ExtractedBatch, Error>> = if wave_batches.len() == 1 {
                vec![self.extract_pdf_batch(path, &wave_batches[0], &sidecar)]
            } else {
                worker::each("evb-search-batch", &wave_batches, |batch| {
                    self.extract_pdf_batch(path, batch, &sidecar)
                })
                .into_iter()
                .map(|batch| batch.unwrap_or_else(|_| Err(Error::new("search", "worker panicked"))))
                .collect()
            };
            for (batch, res) in wave_batches.into_iter().zip(wave_results) {
                let (mut decoded, mut texts, reported_count) = res?;
                if let Some(count) = reported_count {
                    effective_pages = effective_pages.min(count);
                }
                let mut last_reported = 0u32;
                let batch_last = *batch.last().unwrap();
                for page in batch {
                    let Some(text) = decoded.remove(&page).or_else(|| texts.remove(&page)) else {
                        if last_reported > 0 {
                            self.progress(last_reported, pages);
                        }
                        // The engine stops at the document's real page count.
                        return Ok(());
                    };
                    let text = budgeted(text, &mut total_bytes);
                    file.write(page, &text)?;
                    let at_stride = page % PROGRESS_STRIDE == 0 || page == batch_last;
                    if at_stride || text == PageText::OverBudget {
                        self.progress(page, pages);
                        last_reported = 0;
                    } else {
                        last_reported = page;
                    }
                    if text == PageText::OverBudget {
                        return Ok(());
                    }
                }
            }
            self.index.check_source()?;
            self.follow(follow, records, file)?;
        }
        Ok(())
    }

    /// Pages Electron reads from a pure EVB OCR layer's decoded lines.
    /// An inspection that fails leaves every page to the text job, as there.
    fn ocr_substitutions_with_payload(
        &self,
        path: &Path,
        pages: &[u32],
        payload: &str,
        sidecar: &std::sync::Mutex<Option<HashMap<u32, bool>>>,
    ) -> HashMap<u32, PageText> {
        let mut decoded = HashMap::new();
        let Ok(mut result) = self.job(
            &[path],
            json!({"kind": "pdf-operation", "options": {"operation": "ocrTextVisibility",
                "afterPage": 0, "pages": pages, "payload": payload}}),
            &mut |_, _| {},
        ) else {
            return decoded;
        };
        let Ok(visibility) =
            serde_json::from_value::<Vec<Visibility>>(result.report["data"]["pages"].take())
        else {
            return decoded;
        };
        for page in visibility {
            let Some(lines) = page.pure_lines() else {
                continue;
            };
            let uncropped = {
                let mut guard = sidecar.lock().unwrap();
                guard
                    .get_or_insert_with(|| self.crop_statuses(path))
                    .get(&page.page_number)
                    .copied()
                    .unwrap_or(false)
            };
            if !uncropped {
                continue;
            }
            let text = text::ocr_lines_text(lines.iter().map(|line| line.text.as_str()));
            decoded.insert(
                page.page_number,
                if text.len() > text::MAX_PAGE_TEXT_BYTES {
                    PageText::Unavailable
                } else {
                    PageText::Text {
                        text,
                        incomplete: false,
                    }
                },
            );
        }
        decoded
    }

    fn crop_statuses(&self, path: &Path) -> HashMap<u32, bool> {
        let mut statuses = HashMap::new();
        let Ok(result) = self.job(
            &[path],
            json!({"kind": "pdf-operation", "options": {"operation": "readPageSizesSidecar",
                "afterPage": 1}}),
            &mut |_, _| {},
        ) else {
            return statuses;
        };
        let Some(output) = result.output else {
            return statuses;
        };
        #[derive(Deserialize)]
        struct Chunk {
            pages: Vec<SidecarPage>,
        }
        if let Ok(file) = File::open(&output) {
            for line in BufReader::new(file).lines().skip(1).map_while(Result::ok) {
                if let Ok(chunk) = serde_json::from_str::<Chunk>(&line) {
                    for page in chunk.pages {
                        statuses.insert(page.page_number, page.uncropped());
                    }
                }
            }
        }
        let _ = fs::remove_file(output);
        statuses
    }

    /// Electron's `djvuSearchDocument`: every page's zones, in order, with
    /// bounded pipelining to avoid per-page IPC round-trip stalls.
    fn read_djvu(
        &self,
        grant: &Grant,
        revision: &str,
        components: &[(engine::ComponentGrant, String)],
        file: &mut Records,
        records: &Path,
        follow: &mut Option<Follow>,
    ) -> Result<u32, Error> {
        let (mut session, document) = djvu::reopen(grant, revision, components, DJVU_TIMEOUT)?;
        let total = document.page_count;
        let mut total_bytes = 0;
        let mut follow_batch = 0usize;
        let mut next_follow = FIRST_BATCH as u32;
        let (result, has_in_flight) = {
            let session_cell = std::cell::RefCell::new(&mut session);
            pipeline_djvu_pages(
                total,
                DJVU_PIPELINE,
                |page| document.pages[page as usize - 1].is_some(),
                || self.cancelled(),
                |page| {
                    session_cell.borrow_mut().read_djvu_pipelined(
                        u64::from(page),
                        json!({"op": "page-text", "pageNumber": page, "includeZones": true}),
                    )
                },
                |page| {
                    let reply = wait_djvu_page(&self.work.stop, |timeout| {
                        session_cell.borrow_mut().next(timeout)
                    })?;
                    djvu_reply(page, reply, || djvu::recheck(grant, components))
                },
                |page, text| {
                    let text = budgeted(text, &mut total_bytes);
                    file.write(page, &text)?;
                    self.progress(page, total);
                    let over = text == PageText::OverBudget;
                    if page >= next_follow || page == total || over {
                        self.follow(follow, records, file)?;
                        follow_batch += 1;
                        let step = pdf_batch_size(
                            follow_batch,
                            follow.as_ref().is_some_and(|f| !f.finished),
                        );
                        next_follow = page.saturating_add(step);
                    }
                    Ok(!over)
                },
            )
        };
        if has_in_flight {
            let _ = session.cancel(u64::from(total));
        }
        let _ = session.close();
        result
    }

    fn place(&self, placed: &visual::Placement) -> Result<visual::Ranges, Error> {
        let scratch = Scratch::create()?;
        let records = scratch.path().join("placed");
        let mut file = BufWriter::new(File::create(&records)?);
        write_record(&mut file, 1, &placed.text)?;
        file.flush()?;
        let length = file.stream_position()?;
        drop(file);
        let result = self.job(
            &[&records],
            json!({"kind":"search","options":{"op":"pages","revision":self.index.revision,
                "offset":0,"length":length,"query":{"query":placed.query.text,
                "limit":RESULT_LIMIT,"contextChars":CONTEXT_CHARS,"resultOffset":0,
                "matchCase":placed.query.match_case,"wholeWord":placed.query.whole_word,
                "useRegex":placed.query.use_regex,"pages":null}}}),
            &mut |_, _| {},
        )?;
        let matches: Window = serde_json::from_value(result.report["value"].clone())
            .map_err(|error| Error::new("protocol", error))?;
        Ok(placed.ranges(&matches))
    }

    fn lookup(&self, index: &Path, request: &Request) -> Result<Window, Error> {
        let offset = match request.offset {
            Offset::At(at) => json!(at),
            Offset::Last => json!("last"),
        };
        let result = self.job(
            &[index],
            json!({"kind": "search", "options": {"op": "lookup", "revision": self.index.revision,
                "query": {"query": request.query.text, "limit": RESULT_LIMIT,
                    "contextChars": CONTEXT_CHARS, "resultOffset": offset,
                    "matchCase": request.query.match_case, "wholeWord": request.query.whole_word,
                    "useRegex": request.query.use_regex, "pages": null}}}),
            &mut |_, _| {},
        )?;
        match result.report["op"].as_str() {
            Some("matches") => serde_json::from_value(result.report["value"].clone())
                .map_err(|error| Error::new("protocol", error)),
            Some("stale") => Err(Error::new("stale", "the search index is out of date")),
            _ => Err(Error::new("protocol", "unexpected search report")),
        }
    }
}

/// One line of the `text` job: `[page, text, structure]`.
pub(crate) fn pdf_line(line: &[u8]) -> Result<(u32, PageText), Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Geometry {
        page_number: u32,
        view: [f64; 4],
    }
    #[derive(Deserialize)]
    struct Text {
        content: Option<Content>,
        error: Option<String>,
    }
    let (geometry, text, _): (Geometry, Text, IgnoredAny) =
        serde_json::from_slice(line).map_err(|error| Error::new("protocol", error))?;
    if let Some(error) = text.error {
        return Err(Error::new("text", error));
    }
    Ok((
        geometry.page_number,
        text::page_text(text.content.as_ref(), ViewBox::from_view(geometry.view)),
    ))
}

/// Dropping the independent reader on cancellation kills its in-flight page.
fn wait_djvu_page<T>(
    stop: &AtomicBool,
    mut next: impl FnMut(Duration) -> Option<T>,
) -> Result<Option<T>, Error> {
    let deadline = Instant::now() + DJVU_TIMEOUT;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::new("cancelled", "search cancelled"));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        if let Some(reply) = next(left.min(Duration::from_millis(50))) {
            return Ok(Some(reply));
        }
    }
}

/// The answer to one DjVu page's text request. A page the engine refuses is
/// unavailable by itself; a file that changed since the book was opened, or a
/// process that ended, fails the search.
fn djvu_reply(
    page: u32,
    reply: Option<Result<Reply, Error>>,
    unchanged: impl FnOnce() -> Result<(), Error>,
) -> Result<PageText, Error> {
    let asked = u64::from(page);
    match reply {
        None => Err(Error::new("timeout", "no reply from the view process")),
        Some(Ok(Reply::Data {
            generation,
            data: Some(data),
            ..
        })) if generation == asked => Ok(PageText::Text {
            text: djvu_page(&data["value"]),
            incomplete: false,
        }),
        Some(Ok(Reply::Failed {
            generation: Some(generation),
            ..
        })) if generation == asked => {
            unchanged()?;
            Ok(PageText::Unavailable)
        }
        Some(Ok(Reply::Failed { error, .. }) | Err(error)) => Err(error),
        Some(Ok(_)) => Err(Error::new("protocol", "expected DjVu page text")),
    }
}

/// A DjVu `page-text` value as search text.
pub fn djvu_page(value: &Value) -> String {
    djvu_zones(value).text
}

/// One word, letter or line of a DjVu page's text layer.
pub struct DjvuZone {
    /// Its UTF-16 span of the search text. Empty for text that search leaves out.
    pub found: (usize, usize),
    /// Its bytes of the printed text.
    pub printed: std::ops::Range<usize>,
    /// `xmin, ymin, xmax, ymax`, raw image pixels from the bottom left.
    pub rect: [f64; 4],
}

/// A DjVu page's text: as search reads it, and as the page prints it.
pub struct DjvuZones {
    pub text: String,
    pub printed: String,
    /// In reading order. Empty when the text cannot be matched to its places.
    pub zones: Vec<DjvuZone>,
    /// The text root's size, in raw image pixels.
    pub size: (f64, f64),
}

pub fn djvu_zones(value: &Value) -> DjvuZones {
    let zones: Vec<(Option<i64>, &str, [f64; 4])> = value["zones"]
        .as_array()
        .map(|zones| {
            zones
                .iter()
                .filter_map(|zone| {
                    let text = zone["text"].as_str()?;
                    let line = zone["lineId"].as_i64().filter(|id| *id >= 0);
                    let rect = ["xmin", "ymin", "xmax", "ymax"]
                        .map(|k| zone[k].as_f64().unwrap_or(f64::NAN));
                    Some((line, text, rect))
                })
                .collect()
        })
        .unwrap_or_default();
    let pairs: Vec<(Option<i64>, &str)> = zones.iter().map(|(l, t, _)| (*l, *t)).collect();
    let raw = value["text"].as_str().unwrap_or("");
    let character_leaves = value["zones"].as_array().is_some_and(|zones| {
        zones
            .iter()
            .any(|zone| zone["type"].as_str() == Some("char"))
    });
    let (printed, spans) = if character_leaves && !raw.is_empty() {
        text::djvu_character_text(&pairs, raw)
    } else {
        text::djvu_text(&pairs, raw)
    };
    let (text, found) = text::djvu_search_text(&printed, &spans);
    let mut chars = printed.char_indices();
    let (mut unit, mut byte) = (0, 0);
    let mut byte_at = |offset: usize| {
        while unit < offset
            && let Some((start, c)) = chars.next()
        {
            unit += c.len_utf16();
            byte = start + c.len_utf8();
        }
        byte
    };
    // Spans follow the non-empty zones; a page without zones has none.
    let boxes = zones
        .iter()
        .filter(|(_, t, _)| !t.is_empty())
        .map(|(_, _, r)| *r);
    let size = (
        value["pageWidth"].as_f64().unwrap_or(0.0),
        value["pageHeight"].as_f64().unwrap_or(0.0),
    );
    let zones = spans
        .into_iter()
        .zip(found)
        .zip(boxes)
        .map(|(((start, end), found), rect)| DjvuZone {
            found,
            printed: byte_at(start)..byte_at(end),
            rect,
        })
        .collect();
    DjvuZones {
        text,
        printed,
        zones,
        size,
    }
}
