//! Combine Files to PDF and images-to-PDF import (M18 piece 3b, section 9.3 "Images to PDF and
//! combine"), after `pdfConversion.ts` and `openCombinedInputPaths`. The engine's `images-to-pdf` job
//! makes one PDF of PDFs, DjVu documents and images in the order given; the result becomes a new unsaved
//! document (`generated_in`) that opens in a tab of its own, as BASE opens it. Inserting images as pages
//! converts them the same way first (`prepareInsertionSourcePdf`).
use super::{
    Error, PilotEdit,
    combine_progress::{Counter, Progress},
    store_error,
};
use crate::{
    engine::{self, Scratch},
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
    store::{Store, directory::DocumentDirectory},
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

/// Each image page 210 mm wide when the reader asks for equal widths (`PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS`).
pub const MATCHED_IMAGE_PAGE_WIDTH_POINTS: f64 = 595.276;

/// `COMBINE_PDF_EXTENSIONS`.
pub const COMBINABLE: [&str; 12] = [
    "pdf", "djvu", "djv", "png", "jpg", "jpeg", "jp2", "tif", "tiff", "bmp", "webp", "gif",
];

fn extension(path: &Path) -> String {
    crate::application::extension(path).to_ascii_lowercase()
}

/// A file Combine takes.
pub fn combinable(path: &Path) -> bool {
    COMBINABLE.contains(&extension(path).as_str())
}

/// An image file, which opens as a new PDF of its pages.
pub fn is_image(path: &Path) -> bool {
    combinable(path) && !matches!(extension(path).as_str(), "pdf" | "djvu" | "djv")
}

/// `buildCombinedPdfOutputPath`: where Save proposes to write the result. One input keeps its stem;
/// several are `combined-<ms>.pdf` beside the first.
pub fn combined_name(inputs: &[PathBuf]) -> PathBuf {
    let Some(first) = inputs.first() else {
        return PathBuf::from("combined.pdf");
    };
    let dir = first.parent().map(Path::to_owned).unwrap_or_default();
    if inputs.len() == 1 {
        let stem = first.file_stem().unwrap_or_default().to_string_lossy();
        return dir.join(format!("{stem}.pdf"));
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    dir.join(format!("combined-{ms}.pdf"))
}

fn job(inputs: &[PathBuf], match_widths: bool) -> serde_json::Value {
    let names: Vec<String> = inputs
        .iter()
        .map(|path| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let mut options = json!({"names": names, "reportSourceText": true});
    if match_widths {
        options["imagePageWidthPoints"] = json!(MATCHED_IMAGE_PAGE_WIDTH_POINTS);
    }
    json!({"kind": "images-to-pdf", "options": options})
}

/// The result must reopen with the pages the engine reports.
fn checked(
    output: &Path,
    report: &serde_json::Value,
    stopped: &dyn Fn() -> bool,
) -> Result<u64, Error> {
    let reported = report["pageCount"].as_u64();
    let read = engine::read_page_sizes_cancellable(output, stopped)?
        .pages
        .len() as u64;
    if read == 0 || reported != Some(read) {
        return Err(Error::new(
            "protocol",
            "The combined PDF did not reopen as reported",
        ));
    }
    Ok(read)
}

/// An indirect DjVu input is a document of several files: the engine converts it with its components
/// first (`createPdfFileFromInputPaths`), with `convert`. Other inputs stay as they are. Returns the
/// inputs to combine and what keeps the converted ones; `None` once `stopped`.
fn expand_indirect<T>(
    inputs: &[PathBuf],
    stopped: &dyn Fn() -> bool,
    convert: &mut dyn FnMut(Vec<PathBuf>, serde_json::Value) -> Result<(PathBuf, T), Option<Error>>,
) -> Result<(Vec<PathBuf>, Vec<T>), Option<Error>> {
    let mut effective = Vec::with_capacity(inputs.len());
    let mut kept = Vec::new();
    for input in inputs {
        let grants = if crate::djvu::is_djvu(input) {
            let revision = engine::file_revision(input)
                .map_err(|e| classify_input_error(e, std::slice::from_ref(input)))?;
            crate::djvu::components(input, revision, stopped).map_err(|error| {
                error.map(|e| classify_input_error(e, std::slice::from_ref(input)))
            })?
        } else {
            Vec::new()
        };
        if grants.is_empty() {
            effective.push(input.clone());
            continue;
        }
        let ids: Vec<&str> = grants.iter().map(|grant| grant.name.as_str()).collect();
        let job =
            json!({"kind": "djvu-to-pdf", "options": {"components": ids, "resumable": false}});
        let files: Vec<PathBuf> = std::iter::once(input.clone())
            .chain(grants.iter().map(|grant| grant.path.clone()))
            .collect();
        let files_for_error = files.clone();
        let (pdf, holder) = convert(files, job)
            .map_err(|error| error.map(|e| classify_input_error(e, &files_for_error)))?;
        // The engine tells a PDF input by its name.
        let named = pdf.with_extension("pdf");
        std::fs::rename(&pdf, &named).map_err(|error| Some(super::scratch_error(error)))?;
        effective.push(named);
        kept.push(holder);
    }
    Ok((effective, kept))
}

fn no_pdf() -> Error {
    Error::new("protocol", "No PDF was produced")
}

const INPUT_FAILURE_PREFIX: &str = "EVB_COMBINE_INPUT\n";

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct InputFailure {
    pub input: usize,
    pub name: String,
    pub page: Option<u32>,
    pub detail: String,
}

pub(crate) fn input_failure(error: &Error) -> Option<InputFailure> {
    let found: InputFailure =
        serde_json::from_str(error.message.strip_prefix(INPUT_FAILURE_PREFIX)?).ok()?;
    (!found.name.is_empty() && found.page != Some(0)).then_some(found)
}

fn classify_engine_disk_full(error: Error) -> Error {
    if matches!(
        error.code.as_str(),
        "temporary-disk-full" | "app-disk-full" | "disk-full"
    ) {
        return error;
    }
    if super::is_full_disk(&error.message) {
        return Error::new("disk-full", error.message);
    }
    error
}

pub(super) fn classify_input_error(mut error: Error, inputs: &[PathBuf]) -> Error {
    // Already classified by conversion. The message can now be a filename.
    if matches!(error.code.as_str(), "online-only" | "online-only-part") {
        return error;
    }
    // Progress describes completed work. Only the engine's source index
    // identifies a failed input. Never scan its name for OS error numbers.
    let mut failure = input_failure(&error);
    let inputs = if let Some(found) = &mut failure {
        let Some(source) = inputs.get(found.input) else {
            return Error::new("protocol", "Invalid combine failure source");
        };
        found.name = source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        error.message = std::mem::take(&mut found.detail);
        std::slice::from_ref(source)
    } else {
        inputs
    };
    let mut error = classify_engine_disk_full(error);
    // A full disk can be the output or scratch volume even during a read.
    if matches!(
        error.code.as_str(),
        "disk-full" | "app-disk-full" | "temporary-disk-full"
    ) {
        return error;
    }
    if inputs.iter().any(|input| {
        crate::application::online::is_online_only_engine_error(input, &error.code, &error.message)
    }) {
        // An indirect conversion reads the index and all its parts.
        let [input] = inputs else {
            return Error {
                code: "online-only-part".into(),
                ..error
            };
        };
        if failure.is_none() {
            return Error::new(
                "online-only",
                input.file_name().unwrap_or_default().to_string_lossy(),
            );
        }
        error.code = "online-only".into();
    }
    if let Some(mut found) = failure {
        found.detail = error.message;
        let Ok(encoded) = serde_json::to_string(&found) else {
            return Error::new("protocol", "Invalid combine failure detail");
        };
        error.message = format!("{INPUT_FAILURE_PREFIX}{encoded}");
    }
    error
}

pub struct Combined {
    pub output: jobs::Output,
    pub pages: u64,
    pub text_lost: Vec<LostText>,
}

/// A DjVu whose text the PDF does not hold in full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LostText {
    pub file: String,
    /// The DjVu's own page numbers.
    pub pages: Vec<u32>,
}

/// The files that lost text, in the order of `inputs`: the DjVu documents of several files, which
/// were converted before (`converted`), and those the engine's `report` names by their place.
fn text_lost(
    inputs: &[PathBuf],
    converted: Vec<(PathBuf, Vec<u32>)>,
    report: &serde_json::Value,
) -> Vec<LostText> {
    // A file given twice has the place of the first.
    let place = |path: &PathBuf| inputs.iter().position(|input| input == path);
    let mut found: Vec<(usize, Vec<u32>)> = converted
        .into_iter()
        .filter_map(|(path, pages)| Some((place(&path)?, pages)))
        .collect();
    for lost in report["sourceTextLost"].as_array().into_iter().flatten() {
        let input = lost["input"]
            .as_u64()
            .and_then(|at| inputs.get(at as usize));
        if let Some(input) = input.and_then(place) {
            found.push((input, lost_pages(&lost["pages"])));
        }
    }
    found.retain(|(_, pages)| !pages.is_empty());
    found.sort();
    found.dedup();
    found
        .into_iter()
        .filter_map(|(input, pages)| {
            let file = inputs.get(input)?.file_name()?;
            Some(LostText {
                file: file.to_string_lossy().into_owned(),
                pages,
            })
        })
        .collect()
}

fn lost_pages(pages: &serde_json::Value) -> Vec<u32> {
    serde_json::from_value(pages.clone()).unwrap_or_default()
}

/// Combine: `inputs` into one PDF through the job supervisor, which `stop` cancels at any point.
/// `None` when it was stopped. An attributed input error names the source and TIFF frame, and
/// nothing is made; every input stays as it was.
pub fn combine(
    supervisor: &Supervisor,
    owner: OwnerId,
    inputs: &[PathBuf],
    match_widths: bool,
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<Combined, Option<Error>> {
    if inputs.is_empty() || !inputs.iter().all(|input| combinable(input)) {
        return Err(Some(Error::new("invalid-request", "Unsupported input")));
    }
    // Each conversion is a job of its own, which `stop` kills and whose output the next start
    // removes if this process dies.
    let mut converted_lost = Vec::new();
    let (effective, _converted) =
        expand_indirect(inputs, &|| stop.stopped(), &mut |files, job| {
            let source = files[0].clone();
            let spec = Spec {
                owner,
                job,
                inputs: files,
                resumable: false,
            };
            let (output, report) = supervisor.run(spec, stop, &mut |_, _| {})?;
            converted_lost.push((source, lost_pages(&report["sourceTextLostPages"])));
            let output = output.ok_or_else(no_pdf)?;
            Ok((output.path.clone(), output))
        })?;
    if stop.stopped() {
        return Err(None);
    }
    let job = job(&effective, match_widths);
    let spec = Spec {
        owner,
        job,
        inputs: effective,
        resumable: false,
    };
    let mut place = Counter::new(inputs.len());
    let (output, report) = supervisor
        .run_with_progress(spec, stop, &mut |event| {
            progress(place.engine(&event, Instant::now()))
        })
        .map_err(|error| error.map(|error| classify_input_error(error, inputs)))?;
    let output = output.ok_or_else(no_pdf)?;
    progress(place.opening());
    let pages = checked(&output.path, &report, &|| stop.stopped())
        .map_err(|error| (!stop.stopped()).then(|| classify_engine_disk_full(error)))?;
    Ok(Combined {
        output,
        pages,
        text_lost: text_lost(inputs, converted_lost, &report),
    })
}

#[cfg(test)]
pub fn one_pdf(sources: &[PathBuf]) -> Result<(Option<Scratch>, PathBuf, Vec<LostText>), Error> {
    one_pdf_reporting(sources, &Stop::default(), &mut |_| {})
        .map_err(|error| error.unwrap_or_else(no_pdf))
}

/// `sources` as one PDF, for an insertion or an image opened as a document: a single PDF as it is,
/// anything else converted first into scratch that lives as long as the returned holder. On a worker.
/// `None` when `stop` ended it, within a moment and leaving nothing.
pub fn one_pdf_reporting(
    sources: &[PathBuf],
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<(Option<Scratch>, PathBuf, Vec<LostText>), Option<Error>> {
    let stopped = || stop.stopped();
    let ended = |error: Error| (!stop.stopped()).then(|| classify_engine_disk_full(error));
    match sources {
        [] => Err(Some(Error::new("invalid-request", "Nothing to insert"))),
        [only] if extension(only) == "pdf" => Ok((None, only.clone(), Vec::new())),
        _ if !sources.iter().all(|source| combinable(source)) => {
            Err(Some(Error::new("invalid-request", "Unsupported input")))
        }
        _ => {
            let mut converted_lost = Vec::new();
            let (effective, _converted) = expand_indirect(sources, &stopped, &mut |files, job| {
                let source = files[0].clone();
                let scratch = Scratch::create().map_err(|e| Some(super::scratch_error(e)))?;
                let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                let result = engine::run_cancellable(&files, &scratch, job, &stopped, |_, _| {})
                    .map_err(ended)?;
                let pages = lost_pages(&result.report["sourceTextLostPages"]);
                converted_lost.push((source, pages));
                let output = result.output.ok_or_else(no_pdf)?;
                Ok((output, scratch))
            })?;
            let scratch = Scratch::create().map_err(|e| Some(super::scratch_error(e)))?;
            let mut place = Counter::new(sources.len());
            let result = engine::run_reporting(
                &effective.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(&effective, false),
                &stopped,
                |event| progress(place.engine(&event, Instant::now())),
            )
            .map_err(|error| (!stop.stopped()).then(|| classify_input_error(error, sources)))?;
            progress(place.opening());
            let output = result.output.ok_or_else(no_pdf)?;
            checked(&output, &result.report, &stopped).map_err(ended)?;
            let lost = text_lost(sources, converted_lost, &result.report);
            Ok((Some(scratch), output, lost))
        }
    }
}

impl PilotEdit {
    /// A new unsaved document of `bytes` in `store`, which Save offers to write as `name`.
    pub fn generated_in(store: &Store, name: PathBuf, bytes: &Path) -> Result<PilotEdit, Error> {
        let file = name
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .ok_or_else(|| Error::new("name", "The document has no file name"))?;
        let directory =
            DocumentDirectory::generated(store, &file, None, bytes).map_err(store_error)?;
        let mut edits = PilotEdit::with_opened(name, Some(store.clone()), None);
        edits.unpublished = directory.snapshot().needs_publication();
        *edits.document.directory.lock().unwrap() = Some(directory);
        Ok(edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pdf_conversion_requests_source_text_report_and_keeps_pdf_passthrough() {
        let request = job(&[PathBuf::from("book.djvu")], false);
        assert_eq!(
            request["options"]["reportSourceText"],
            json!(true),
            "insert conversion job must ask the engine to report DjVu source-text loss"
        );
        let single_pdf = PathBuf::from("/tmp/passthrough.pdf");
        let (scratch, path, lost) = one_pdf(std::slice::from_ref(&single_pdf)).unwrap();
        assert!(scratch.is_none());
        assert_eq!(path, single_pdf);
        assert!(lost.is_empty());
    }

    #[test]
    fn lost_text_names_each_file_once_in_the_order_given() {
        let inputs = ["a/several.djvu", "a/photo.png", "b/one.djvu", "b/one.djvu"];
        let inputs = inputs.map(PathBuf::from);
        let report = json!({"sourceTextLost": [
            {"input": 2, "pages": [3, 4]},
            {"input": 3, "pages": [3, 4]},
        ]});
        let converted = vec![(inputs[0].clone(), vec![12])];
        let lost = |file: &str, pages: &[u32]| LostText {
            file: file.into(),
            pages: pages.to_vec(),
        };
        assert_eq!(
            text_lost(&inputs, converted, &report),
            [lost("several.djvu", &[12]), lost("one.djvu", &[3, 4])]
        );
        let kept = vec![(inputs[0].clone(), Vec::new())];
        assert!(text_lost(&inputs, kept, &json!({"pageCount": 4})).is_empty());
    }

    #[test]
    fn temp_disk_full_and_engine_failures_do_not_blame_an_innocent_combine_input() {
        let inputs = [
            PathBuf::from("a/first.pdf"),
            PathBuf::from("b/innocent.pdf"),
        ];
        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        let full = Error::new("io", format!("write failed: {enospc}"));
        let mapped = classify_input_error(full, &inputs);
        assert_eq!(mapped.code, "disk-full");
        assert!(
            !mapped.message.contains("innocent.pdf"),
            "disk-full error must not blame the next good input: {}",
            mapped.message
        );
        let explicit_temp = classify_input_error(
            super::super::scratch_error(std::io::Error::from(std::io::ErrorKind::StorageFull)),
            &inputs,
        );
        assert_eq!(explicit_temp.code, "temporary-disk-full");
        assert!(matches!(
            explicit_temp.user_reason,
            Some(crate::engine::UserReason::TemporaryDiskFull(_))
        ));

        let crash = classify_input_error(Error::new("exited", "engine exited"), &inputs);
        assert_eq!(crash.code, "exited");

        let attributed = |code: &str, detail: &str| {
            let source = json!({"input": 1, "name": format!("scratch ({enospc}).pdf"), "page": 7, "detail": detail});
            Error::new(code, format!("{INPUT_FAILURE_PREFIX}{source}"))
        };
        let damaged = classify_input_error(attributed("corrupt-xref", "bad xref"), &inputs);
        let source = input_failure(&damaged).unwrap();
        assert_eq!(source.name, "innocent.pdf");
        assert_eq!(source.page, Some(7));
        assert_eq!(source.detail, "bad xref");
        let unknown = classify_input_error(attributed("io", "read failed"), &inputs[..1]);
        assert_eq!(unknown.code, "protocol");
        assert!(input_failure(&unknown).is_none());
        let full = classify_input_error(
            attributed("io", &format!("write failed: {enospc}")),
            &inputs,
        );
        assert_eq!(full.code, "disk-full");
        assert!(!full.message.contains("innocent.pdf"));
        assert!(!full.message.contains(INPUT_FAILURE_PREFIX));

        // Online-only input reports online-only on positive recall failure, without
        // overriding unrelated scratch or format failures.
        let dir = tempfile::tempdir().unwrap();
        let cloud = dir.path().join("remote.pdf");
        std::fs::write(&cloud, b"%PDF-1.4\n").unwrap();
        let _online = crate::application::online::FakeOnline::mark(&cloud);
        let cloud_inputs = [inputs[0].clone(), cloud.clone()];
        #[cfg(target_os = "macos")]
        let recall = std::io::Error::from_raw_os_error(60);
        #[cfg(all(unix, not(target_os = "macos")))]
        let recall = std::io::Error::from_raw_os_error(110);
        #[cfg(windows)]
        let recall = std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING as i32,
        );
        let cloud_err = classify_input_error(
            attributed("io", &format!("could not read: {recall}")),
            &cloud_inputs,
        );
        assert_eq!(cloud_err.code, "online-only");
        let source = input_failure(&cloud_err).unwrap();
        assert_eq!(source.name, "remote.pdf");
        assert_eq!(source.page, Some(7));

        // A different online-only entry cannot explain a timeout on the local file.
        #[cfg(unix)]
        {
            let local_err = classify_input_error(
                attributed("io", &format!("could not read: {recall}")),
                &[cloud.clone(), inputs[0].clone()],
            );
            assert_eq!(local_err.code, "io");
            assert_eq!(input_failure(&local_err).unwrap().name, "first.pdf");
        }

        // Indirect DjVu component recall failure also classifies as online-only.
        let indirect_err = classify_input_error(
            Error::new("io", format!("component read failed: {recall}")),
            std::slice::from_ref(&cloud),
        );
        assert_eq!(indirect_err.code, "online-only");
        assert_eq!(indirect_err.message, "remote.pdf");

        let scratch_err = classify_input_error(
            Error::new("native-failure", "failed to create scratch dir"),
            &cloud_inputs,
        );
        assert_eq!(scratch_err.code, "native-failure");
    }

    #[test]
    fn indirect_recall_without_identification_keeps_the_diagnostic_and_names_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("local-index.djvu");
        let part = dir.path().join("page.djvu");
        let _online = crate::application::online::FakeOnline::mark(&part);
        #[cfg(unix)]
        let cause = std::io::Error::from_raw_os_error(libc::ETIMEDOUT);
        #[cfg(windows)]
        let cause = std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING as i32,
        );
        let diagnostic = format!("reading indirect document: {cause}");
        let mapped = classify_input_error(Error::new("io", &diagnostic), &[index, part]);
        assert_eq!(mapped.message, diagnostic);
        assert_eq!(mapped.code, "online-only-part");
    }

    #[test]
    fn combine_engine_enospc_uses_neutral_disk_full_instead_of_claiming_temporary_disk() {
        let inputs = [
            PathBuf::from("a/first.pdf"),
            PathBuf::from("b/innocent.pdf"),
        ];
        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        let mapped =
            classify_input_error(Error::new("io", format!("write failed: {enospc}")), &inputs);
        assert_eq!(mapped.code, "disk-full");
        assert!(
            mapped.user_reason.is_none(),
            "unknown-volume engine ENOSPC must not claim TemporaryDiskFull: {mapped:?}"
        );
    }
}
