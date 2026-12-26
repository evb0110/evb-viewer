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
pub mod view;
#[cfg(target_family = "wasm")]
mod wasm;
#[cfg(not(target_family = "wasm"))]
use files::Files;
#[cfg(target_family = "wasm")]
use wasm::Files;

use evb_native_support::{job::Host, NativeErrorCode, NativeErrorEnvelope};
pub use protocol::Event;
use protocol::{Job, JobResult, Outcome, Request};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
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
    memory_mb: Option<usize>,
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

    #[cfg(not(target_family = "wasm"))]
    fn input_stamp(&self, index: usize) -> io::Result<Option<evb_native_support::job::InputStamp>> {
        self.files.input_stamp(index).map(Some)
    }

    #[cfg(not(target_family = "wasm"))]
    fn worker_reader(
        &self,
        index: usize,
    ) -> io::Result<Option<Box<dyn evb_native_support::job::ReadSeek + Send>>> {
        self.files.worker_reader(index).map(Some)
    }

    #[cfg(not(target_family = "wasm"))]
    fn worker_spool(
        &self,
        name: &str,
    ) -> io::Result<Option<Box<dyn evb_native_support::job::ReadWriteSeek + Send>>> {
        self.files.worker_spool(name).map(Some)
    }

    fn workers(&self) -> usize {
        match self.control.limit.load(Ordering::Relaxed) {
            0 => self.workers,
            limit => self.workers.min(limit),
        }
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

fn execute(
    request: &Request,
    control: &Control,
    disk_full: &Arc<AtomicBool>,
    notify: &dyn Fn(Event),
) -> Result<JobResult> {
    if control.cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    let mut host = Context {
        files: Files::with_disk_full(&request.inputs, &request.scratch, Arc::clone(disk_full)),
        control,
        notify,
        workers: worker_count(request),
        memory_mb: request.memory_mb,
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
        Job::DjvuToPdf(options) if options.resumable == Some(false) => "result".to_string(),
        Job::ImageExport(options) if options.is_print() => "result".to_string(),
        Job::Ocr(options) if options.select_only == Some(true) => "result".to_string(),
        Job::ScanConvert(options)
            if options.preview.is_some() || options.calibrate == Some(true) =>
        {
            "result".to_string()
        }
        Job::Ocr(_)
        | Job::ScanDetect(_)
        | Job::ScanConvert(_)
        | Job::DjvuToPdf(_)
        | Job::ImageExport(_) => identity(&host, request, control)?,
    };
    host.files.prepare(&id)?;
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
        Job::Ocr(options) => {
            if request.inputs.len() != options.models.len() + 1 {
                return Err("Each OCR model needs one input after the PDF".into());
            }
            Outcome::Ocr(ocr::run(&host, options)?)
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

pub(crate) fn is_disk_full_error(error: &(dyn Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(err) = current {
        if err.downcast_ref::<io::Error>().is_some_and(|io_err| {
            matches!(
                io_err.kind(),
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
            )
        }) {
            return true;
        }
        current = err.source();
    }
    false
}

fn error_event(error: &(dyn Error + 'static), cancelled: bool, disk_full: bool) -> Event {
    let envelope = NativeErrorEnvelope::from_error(error);
    Event::Error {
        code: if cancelled {
            "cancelled".into()
        } else if is_disk_full_error(error) || (envelope.code == NativeErrorCode::Io && disk_full) {
            "disk-full".into()
        } else {
            envelope.code.to_string()
        },
        message: envelope.message,
    }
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
    let disk_full = Arc::new(AtomicBool::new(false));
    match execute(&request, control, &disk_full, notify) {
        Ok(result) => Event::Result {
            result: Box::new(result),
        },
        Err(error) => error_event(
            error.as_ref(),
            control.cancelled.load(Ordering::Relaxed),
            disk_full.load(Ordering::Acquire),
        ),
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
fn combine_plan_rejects_replaced_native_tiff_at_same_length() {
    use std::{
        fs,
        time::{Duration, UNIX_EPOCH},
    };
    // Two benign 1x1 strips and a complete IFD per frame. The one-frame
    // version has its first next-IFD link cleared, but identical file length.
    const IFD: usize = 2 + 9 * 12 + 4;
    const FRAME: usize = IFD + 2;
    let mut two = b"II*\0".to_vec();
    two.extend_from_slice(&8u32.to_le_bytes());
    for frame in 0..2 {
        let offset = 8 + FRAME * frame;
        two.extend_from_slice(&9u16.to_le_bytes());
        for (tag, kind, value) in [
            (256u16, 4u16, 1u32),
            (257, 4, 1),
            (258, 3, 8),
            (259, 3, 1),
            (262, 3, 1),
            (273, 4, (offset + IFD) as u32),
            (277, 3, 1),
            (278, 4, 1),
            (279, 4, 1),
        ] {
            two.extend_from_slice(&tag.to_le_bytes());
            two.extend_from_slice(&kind.to_le_bytes());
            two.extend_from_slice(&1u32.to_le_bytes());
            two.extend_from_slice(&value.to_le_bytes());
        }
        two.extend_from_slice(
            &(if frame == 0 {
                (offset + FRAME) as u32
            } else {
                0
            })
            .to_le_bytes(),
        );
        two.extend_from_slice(&[77, 0]);
    }
    let mut one = two.clone();
    one[8 + IFD - 4..8 + IFD].fill(0);
    let root = std::env::temp_dir().join(format!("evb-combine-replaced-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let a = root.join("a.tiff");
    let b = root.join("b.tiff");
    fs::write(&a, &one).unwrap();
    fs::write(&b, &two).unwrap();
    let old_time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let new_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::OpenOptions::new()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let inputs = [
        a.to_string_lossy().into_owned(),
        b.to_string_lossy().into_owned(),
    ];
    let control = Control::default();
    let notify = |_: Event| {};
    let host = Context {
        files: Files::new(&inputs, root.to_str().unwrap()),
        control: &control,
        notify: &notify,
        workers: 2,
        memory_mb: Some(2048),
    };
    let names = ["a.tiff".into(), "b.tiff".into()];
    let plan = evb_pdf_image_combine::job::plan_images(&host, &names, 0, 2).unwrap();
    // B was the last preflight source, so A's native handle is no longer pinned.
    fs::rename(&a, root.join("old.tiff")).unwrap();
    fs::write(&a, &two).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(new_time)
        .unwrap();
    assert_eq!(one.len(), two.len());
    let mut output = Vec::new();
    let error = evb_pdf_image_combine::job::write_images_planned(
        &host,
        &mut output,
        &names,
        0,
        &plan,
        None,
    )
    .unwrap_err()
    .to_string();
    drop(host);
    fs::remove_dir_all(&root).unwrap();
    let input: serde_json::Value =
        serde_json::from_str(error.strip_prefix("EVB_COMBINE_INPUT\n").unwrap()).unwrap();
    assert_eq!(input["input"], 0);
    assert_eq!(input["name"], "a.tiff");
    assert_eq!(input["page"], 1);
    assert!(input["detail"]
        .as_str()
        .unwrap()
        .contains("changed after metadata preflight"));
    assert!(output.is_empty());
}

#[cfg(test)]
#[test]
fn disk_full_io_errors_emit_structured_code_without_misclassifying_filenames() {
    use evb_native_support::NativeError;

    let storage_full = io::Error::from(io::ErrorKind::StorageFull);
    assert!(matches!(
        error_event(&storage_full, false, false),
        Event::Error { ref code, .. } if code == "disk-full"
    ));

    let quota = io::Error::from(io::ErrorKind::QuotaExceeded);
    assert!(matches!(
        error_event(&quota, false, false),
        Event::Error { ref code, .. } if code == "disk-full"
    ));

    // Wrapped NativeErrorCode::Io preserves disk-full when Host observed StorageFull/QuotaExceeded.
    let wrapped_io = NativeError::new(NativeErrorCode::Io, "write failed");
    assert!(matches!(
        error_event(&wrapped_io, false, true),
        Event::Error { ref code, .. } if code == "disk-full"
    ));

    // A filename containing "(os error 28)" or "(os error 112)" never becomes disk-full.
    for os_err in [28, 112] {
        let too_large = NativeError::new(
            NativeErrorCode::TooLarge,
            format!("Image is too large to combine: scan (os error {os_err}).png"),
        );
        assert!(matches!(
            error_event(&too_large, false, true),
            Event::Error { ref code, .. } if code == "too-large"
        ));
        let plain_io = NativeError::new(
            NativeErrorCode::Io,
            format!("cannot read scan (os error {os_err}).png"),
        );
        assert!(matches!(
            error_event(&plain_io, false, false),
            Event::Error { ref code, .. } if code == "io"
        ));
    }
}
