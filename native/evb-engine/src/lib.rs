//! A job owns an immutable set of inputs and produces files in private scratch.
//! Only the caller can publish them into a document store.
#[cfg(any(target_os = "android", test))]
mod android;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
mod djvu_read;
mod djvu_text;
#[cfg(not(target_family = "wasm"))]
mod files;
mod image_export;
pub mod ocr;
mod page;
mod pdf;
mod protocol;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub mod system_fonts;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub mod view;
#[cfg(target_family = "wasm")]
mod wasm;
#[cfg(not(target_family = "wasm"))]
use files::Files;
#[cfg(target_family = "wasm")]
use wasm::Files;

use evb_native_support::{batch::DEFAULT_MEMORY_MB, job::Host, NativeErrorEnvelope};
pub use protocol::Event;
use protocol::{Job, JobResult, Outcome, Request};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    io::{self, Write},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Default)]
pub struct Control {
    cancelled: std::sync::Arc<AtomicBool>,
    limit: AtomicUsize,
}

impl Control {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn set_concurrency(&self, limit: usize) {
        self.limit.store(limit, Ordering::Relaxed);
    }
}

struct Context<'a> {
    files: Files<'a>,
    control: &'a Control,
    notify: &'a dyn Fn(Event),
    workers: usize,
    last_safe_workers: AtomicUsize,
    memory_mb: Option<usize>,
    total_mb: Option<usize>,
    available_memory_mb: fn() -> Option<usize>,
}

impl Context<'_> {
    fn report(&self, event: Event) -> io::Result<()> {
        if self.control.cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        (self.notify)(event);
        Ok(())
    }
}

impl Host for Context<'_> {
    #[cfg(not(target_family = "wasm"))]
    fn input_file(&self, index: usize) -> Option<std::fs::File> {
        self.files.with_source(index, |file| file.try_clone()).ok()
    }

    fn cancel_flag(&self) -> Option<std::sync::Arc<AtomicBool>> {
        Some(self.control.cancelled.clone())
    }

    fn input_len(&self, index: usize) -> io::Result<u64> {
        self.files.input_len(index)
    }

    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.files.read_at(index, offset, buffer)
    }

    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        self.files.create(name)
    }

    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        self.files.scratch(name)
    }

    fn scratch_len(&self, name: &str) -> io::Result<Option<u64>> {
        self.files.scratch_len(name)
    }

    fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.files.read_scratch_at(name, offset, buffer)
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.files.rename(from, to)
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        self.files.remove(name)
    }

    fn progress(&self, completed: u32, total: u32) -> io::Result<()> {
        self.progress_detail(completed, total, None, None)
    }

    fn progress_detail(
        &self,
        completed: u32,
        total: u32,
        phase: Option<&'static str>,
        page: Option<u32>,
    ) -> io::Result<()> {
        self.report(Event::Progress {
            completed,
            total,
            phase,
            page,
            input: None,
            pages: None,
        })
    }

    fn progress_input(
        &self,
        completed: u32,
        total: u32,
        phase: &'static str,
        at: evb_native_support::job::InputProgress,
    ) -> io::Result<()> {
        self.report(Event::Progress {
            completed,
            total,
            phase: Some(phase),
            page: at.page,
            input: Some(at.input),
            pages: at.pages,
        })
    }

    fn workers(&self) -> usize {
        let ceiling = match self.control.limit.load(Ordering::Relaxed) {
            0 => self.workers,
            limit => self.workers.min(limit),
        };
        let avail = (self.available_memory_mb)();
        let safe = evb_native_support::batch::live_worker_count_or_keep(
            self.workers,
            avail,
            self.last_safe_workers.load(Ordering::Relaxed),
        );
        if avail.is_some() {
            self.last_safe_workers.store(safe, Ordering::Relaxed);
        }
        safe.min(ceiling)
    }

    fn picture_bytes(&self) -> usize {
        // The renderer admits one large picture. Leave half the job for concurrent pages.
        let cap = self.memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
        evb_native_support::job::picture_bytes(self.total_mb.or(self.memory_mb))
            .min(cap.saturating_mul(1 << 19))
    }

    fn memory_mb(&self) -> Option<usize> {
        self.memory_mb
    }
}

fn worker_count(request: &Request) -> usize {
    let cores = request
        .cores
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    evb_native_support::batch::worker_count(cores, request.memory_mb)
}

fn identity(host: &impl Host, request: &Request, control: &Control) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(option_env!("EVB_NATIVE_BUILD_ID_EVB_ENGINE").unwrap_or(env!("CARGO_PKG_VERSION")));
    hash.update(serde_json::to_vec(&request.job)?);
    for index in 0..request.inputs.len() {
        hash.update(host.input_len(index)?.to_le_bytes());
        hash_input(host, index, &mut hash, control)?;
    }
    hex(hash)
}

fn hash_input(host: &impl Host, index: usize, hash: &mut Sha256, control: &Control) -> Result<u64> {
    let len = host.input_len(index)?;
    let mut buffer = vec![0; len.min(1 << 20) as usize];
    let mut offset = 0;
    while offset < len {
        if control.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let size = (len - offset).min(buffer.len() as u64) as usize;
        host.read_at(index, offset, &mut buffer[..size])?;
        hash.update(&buffer[..size]);
        offset += size as u64;
    }
    Ok(len)
}

fn hex(hash: Sha256) -> Result<String> {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

fn execute(request: &Request, control: &Control, notify: &dyn Fn(Event)) -> Result<JobResult> {
    if control.cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    let workers = worker_count(request);
    let mut host = Context {
        files: Files::new(&request.inputs, &request.scratch),
        control,
        notify,
        workers,
        last_safe_workers: AtomicUsize::new(workers),
        memory_mb: request.memory_mb,
        total_mb: request.total_mb,
        available_memory_mb: evb_native_support::batch::host_available_memory_mb,
    };
    // A range read has no resumable outputs. Hashing the entire document
    // here would turn a one-page query into a full scan.
    let id = match &request.job {
        #[cfg(not(any(target_family = "wasm", target_os = "android")))]
        Job::Search(evb_pdf_search::job::SearchTask::Clear) => String::from("search"),
        Job::PdfOperation(options)
            if options.operation == evb_pdf_page_ops::FileOperation::TextBoxAppearance =>
        {
            "result".to_string()
        }
        _ if request.inputs.is_empty() => {
            return Err("A document job needs at least one input".into())
        }
        #[cfg(not(any(target_family = "wasm", target_os = "android")))]
        Job::Search(_) => String::from("search"),
        #[cfg(not(any(target_family = "wasm", target_os = "android")))]
        Job::DjvuRead(_) => String::from("djvu-read"),
        Job::Fingerprint
        | Job::PdfOperation(_)
        | Job::PdfStructure(_)
        | Job::Optimize(_)
        | Job::ImagesToPdf(_) => "result".to_string(),
        #[cfg(not(target_family = "wasm"))]
        Job::OcrLanguage(_) | Job::OcrWrite(_) | Job::OcrScanLanguage(_) => "result".to_string(),
        Job::DjvuToPdf(options) if options.resumable == Some(false) => "result".to_string(),
        Job::ImageExport(options) if options.is_print() => "result".to_string(),
        Job::Ocr(options) if options.select_only == Some(true) => "result".to_string(),
        Job::ScanConvert(options)
            if options.preview.is_some() || options.calibrate == Some(true) =>
        {
            "result".to_string()
        }
        #[cfg(not(target_family = "wasm"))]
        Job::OcrPages(_) => identity(&host, request, control)?,
        Job::Ocr(_)
        | Job::ScanDetect(_)
        | Job::ScanConvert(_)
        | Job::DjvuToPdf(_)
        | Job::ImageExport(_) => identity(&host, request, control)?,
    };
    host.files.prepare(&id)?;
    #[cfg(not(target_family = "wasm"))]
    if matches!(request.job, Job::ScanConvert(_))
        || matches!(&request.job, Job::PdfOperation(op) if matches!(op.operation,
            evb_pdf_page_ops::FileOperation::SaveMutations | evb_pdf_page_ops::FileOperation::AnnotationNameIndex))
    {
        if let Some(limit) = request.scratch_limit {
            host.files.limit_writes(limit)?;
        }
    }
    let outcome = match &request.job {
        Job::DjvuToPdf(options) => {
            let components = options.components.as_deref().unwrap_or_default();
            if components.len() + 1 != request.inputs.len() {
                return Err("Each DjVu component needs a source".into());
            }
            let defaults = evb_djvu::ConversionOptions::default();
            let conversion = evb_djvu::ConversionOptions {
                page_numbers: options.page_numbers.clone(),
                pdf_strategy: options.pdf_strategy.unwrap_or(defaults.pdf_strategy),
                subsample: options.subsample.unwrap_or(defaults.subsample),
                preserve_bookmarks: options
                    .preserve_bookmarks
                    .unwrap_or(defaults.preserve_bookmarks),
                report_source_text: options
                    .report_source_text
                    .unwrap_or(defaults.report_source_text),
                max_output_bytes: options
                    .max_output_bytes
                    .unwrap_or(defaults.max_output_bytes),
                resumable: options.resumable.unwrap_or(defaults.resumable),
            };
            let result = evb_djvu::convert_job(&host, &conversion, components, djvu_text::draw)?;
            Outcome::DjvuToPdf(protocol::DjvuReport {
                page_count: result.page_count,
                source_text_not_preserved: result.source_text_not_preserved,
                source_text_lost_pages: result.source_text_lost_pages,
                unresolved_bookmarks: result.unresolved_bookmarks,
                strategy: result.strategy,
            })
        }
        #[cfg(not(any(target_family = "wasm", target_os = "android")))]
        Job::DjvuRead(options) => {
            Outcome::DjvuRead(djvu_read::run(&host, options, request.inputs.len())?)
        }
        Job::Fingerprint => {
            let mut hash = Sha256::new();
            let bytes = hash_input(&host, 0, &mut hash, control)?;
            Outcome::Fingerprint(protocol::Fingerprint {
                bytes,
                sha256: hex(hash)?,
            })
        }
        #[cfg(not(target_family = "wasm"))]
        Job::OcrScanLanguage(pages) => Outcome::OcrScanLanguage(ocr::scan_language(&host, *pages)?),
        #[cfg(not(target_family = "wasm"))]
        Job::OcrLanguage(pages) => Outcome::OcrLanguage(ocr::suggest_language(&host, *pages)?),
        Job::Ocr(options) => {
            if request.inputs.len() != options.models.len() + 1 {
                return Err("Each OCR model needs one input after the PDF".into());
            }
            Outcome::Ocr(ocr::run(&host, options)?)
        }
        #[cfg(not(target_family = "wasm"))]
        Job::OcrPages(options) => {
            if request.inputs.len() != options.models.len() + 1 {
                return Err("Each OCR model needs one input after the PDF".into());
            }
            Outcome::OcrPages(ocr::recognize(&host, options, false)?)
        }
        #[cfg(not(target_family = "wasm"))]
        Job::OcrWrite(options) => {
            if request.inputs.len() != options.pages.len() + 1 {
                return Err("Each finished page needs one input after the PDF".into());
            }
            Outcome::OcrWrite(ocr::write(&host, options)?)
        }
        Job::Optimize(options) => {
            Outcome::Optimize(evb_pdf_page_ops::optimization::optimize(&host, options)?)
        }
        Job::ScanDetect(options) => {
            if request.inputs.len() != 1 {
                return Err("Scan detection needs a single PDF".into());
            }
            Outcome::ScanDetect(evb_scan_job::detect(&host, options)?)
        }
        Job::ScanConvert(options) => {
            if request.inputs.len() != 1 + usize::from(options.detection.unwrap_or_default()) {
                return Err(
                    "Scan conversion requires a PDF and any selected detection records".into(),
                );
            }
            Outcome::ScanConvert(evb_scan_job::convert(&host, options)?)
        }
        Job::PdfOperation(options) => {
            Outcome::PdfOperation(page::execute(&host, request, options)?)
        }
        Job::PdfStructure(op) => {
            Outcome::PdfStructure(pdf::structure(&host, op, request.inputs.len())?)
        }
        #[cfg(not(any(target_family = "wasm", target_os = "android")))]
        Job::Search(options) => Outcome::Search(evb_pdf_search::job::run(&host, options)?),
        Job::ImageExport(options) => {
            Outcome::ImageExport(image_export::run(&host, options, request.inputs.len())?)
        }
        Job::ImagesToPdf(options) => {
            if request.inputs.len() != options.names.len() {
                return Err("Each image needs one file name".into());
            }
            Outcome::ImagesToPdf(pdf::combine(&host, options)?)
        }
    };
    Ok(JobResult {
        output: host.files.output(),
        outcome,
    })
}

pub fn run(json: &[u8], control: &Control, notify: &dyn Fn(u32, u32)) -> Event {
    run_with_progress(json, control, &|event| {
        if let Event::Progress {
            completed, total, ..
        } = event
        {
            notify(completed, total);
        }
    })
}

pub fn run_with_progress(json: &[u8], control: &Control, notify: &dyn Fn(Event)) -> Event {
    let request = match serde_json::from_slice(json) {
        Ok(value) => value,
        Err(error) => {
            return Event::Error {
                code: "invalid-request".into(),
                message: error.to_string(),
            }
        }
    };
    match execute(&request, control, notify) {
        Ok(result) => Event::Result {
            result: Box::new(result),
        },
        Err(error) => {
            let error = NativeErrorEnvelope::from_error(error.as_ref());
            Event::Error {
                code: if control.cancelled.load(Ordering::Relaxed) {
                    "cancelled".into()
                } else {
                    error.code.to_string()
                },
                message: error.message,
            }
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn non_resumable_jobs_skip_input_hash_and_use_result_scratch() {
    use serde_json::json;
    use std::{fs, path::Path};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let policy_pdf = root.join("tests/fixtures/pdf-raster/policy.pdf");
    let scratch = std::env::temp_dir().join(format!("evb-no-hash-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);

    // Print ImageExport is never resumed across invocations, so it must skip
    // full-file SHA-256 identity hashing and write directly under `result/output`.
    let print_req = json!({
        "inputs": [&policy_pdf],
        "scratch": &scratch,
        "job": { "kind": "image-export", "options": { "source": "pdf", "format": "png", "desktop": true, "print": true } }
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&print_req).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    assert_eq!(
        event["result"]["output"].as_str(),
        Some("result/output"),
        "non-resumable print job must not hash input into a content-addressed scratch dir"
    );

    // ImagesToPdf is also non-resumable (no checkpoints).
    let png_bytes = fs::read(scratch.join("result/output")).unwrap();
    let img_path = scratch.join("sample.png");
    fs::write(&img_path, &png_bytes).unwrap();
    let combine_req = json!({
        "inputs": [&img_path],
        "scratch": &scratch,
        "job": { "kind": "images-to-pdf", "options": { "names": ["sample.png"] } }
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&combine_req).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    let _ = fs::remove_dir_all(&scratch);
    assert_eq!(event["type"], "result", "{event}");
    assert_eq!(
        event["result"]["output"].as_str(),
        Some("result/output"),
        "images-to-pdf must not hash inputs into a content-addressed scratch dir"
    );
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn context_workers_throttles_during_memory_dip_and_recovers_to_max_workers() {
    static SIMULATED_AVAIL_MB: AtomicUsize = AtomicUsize::new(512);
    fn simulated_available() -> Option<usize> {
        Some(SIMULATED_AVAIL_MB.load(Ordering::SeqCst))
    }

    let control = Control::default();
    let notify = |_: Event| {};
    let scratch = std::env::temp_dir().join(format!("evb-ctx-mem-{}", std::process::id()));
    let host = Context {
        files: Files::new(&[], scratch.to_str().unwrap()),
        control: &control,
        notify: &notify,
        workers: 4,
        last_safe_workers: AtomicUsize::new(4),
        memory_mb: Some(4096),
        total_mb: None,
        available_memory_mb: simulated_available,
    };

    // During a short dip, live workers drop to 1 while the job's ceiling stays 4.
    SIMULATED_AVAIL_MB.store(512, Ordering::SeqCst);
    assert_eq!(host.workers(), 1);

    // Once the dip ends, subsequent page admissions recover automatically.
    SIMULATED_AVAIL_MB.store(4096, Ordering::SeqCst);
    assert_eq!(host.workers(), 4);

    // Explicit control concurrency cap still wins over available memory.
    control.set_concurrency(2);
    assert_eq!(host.workers(), 2);
}

#[cfg(all(test, not(target_family = "wasm")))]
#[test]
fn context_workers_treats_zero_as_one_and_failed_query_keeps_last_safe_allowance() {
    use std::sync::atomic::AtomicI64;

    // -1 simulates a failed OS memory query (`None`); >= 0 simulates a successful reading in MiB.
    static SIMULATED_AVAIL_MB: AtomicI64 = AtomicI64::new(4096);
    fn simulated_available() -> Option<usize> {
        let value = SIMULATED_AVAIL_MB.load(Ordering::SeqCst);
        usize::try_from(value).ok()
    }

    let control = Control::default();
    let notify = |_: Event| {};
    let scratch = std::env::temp_dir().join(format!("evb-ctx-zero-{}", std::process::id()));
    let host = Context {
        files: Files::new(&[], scratch.to_str().unwrap()),
        control: &control,
        notify: &notify,
        workers: 4,
        last_safe_workers: AtomicUsize::new(4),
        memory_mb: Some(4096),
        total_mb: None,
        available_memory_mb: simulated_available,
    };

    assert_eq!(host.workers(), 4);

    // Successful "0 MiB free" must produce the smallest worker allowance (1).
    SIMULATED_AVAIL_MB.store(0, Ordering::SeqCst);
    assert_eq!(host.workers(), 1);

    // A genuinely failed query immediately after a dip must keep the last known
    // safe allowance (1) rather than jumping back to the full ceiling (4).
    SIMULATED_AVAIL_MB.store(-1, Ordering::SeqCst);
    assert_eq!(host.workers(), 1);

    // Recovery only happens after a fresh successful healthy reading.
    SIMULATED_AVAIL_MB.store(4096, Ordering::SeqCst);
    assert_eq!(host.workers(), 4);
}
