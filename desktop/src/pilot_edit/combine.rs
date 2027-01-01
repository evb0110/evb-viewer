//! Combine Files to PDF and images-to-PDF import (M18 piece 3b, section 9.3 "Images to PDF and
//! combine"), after `pdfConversion.ts` and `openCombinedInputPaths`. The engine's `images-to-pdf` job
//! makes one PDF of PDFs, DjVu documents and images in the order given; the result becomes a new unsaved
//! document (`adopt_result`) that opens in a tab of its own, as BASE opens it. Inserting images as pages
//! converts them the same way first (`prepareInsertionSourcePdf`).
use super::{
    Error, PilotEdit,
    combine_progress::{Counter, Progress},
    store_error,
};
use crate::{
    application::{ending, format},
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

/// A file Combine takes.
pub fn combinable(path: &Path) -> bool {
    format(path).is_some()
}

/// An image file, which opens as a new PDF of its pages.
pub fn is_image(path: &Path) -> bool {
    ending(path).is_some_and(image_format)
}

pub(crate) fn image_format(format: &str) -> bool {
    !matches!(format, "pdf" | "djvu" | "djv")
}

/// `buildCombinedPdfOutputPath`: where Save proposes to write the result. One input keeps its stem;
/// several are `combined-<ms>.pdf` beside the first.
pub fn combined_name(inputs: &[PathBuf]) -> PathBuf {
    let Some(first) = inputs.first() else {
        return PathBuf::from("combined.pdf");
    };
    let dir = first.parent().map(Path::to_owned).unwrap_or_default();
    if inputs.len() == 1 {
        // In "Invoice 12.2024" the year is no ending.
        let stem = match ending(first) {
            Some(_) => first.file_stem(),
            None => first.file_name(),
        };
        let stem = stem.unwrap_or_default().to_string_lossy();
        return dir.join(format!("{stem}.pdf"));
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    dir.join(format!("combined-{ms}.pdf"))
}

/// A conversion makes one decision per input. In particular, an unfamiliar name
/// must not be reopened just to decide which suffix to send to the engine.
fn input_formats(inputs: &[PathBuf]) -> Result<Vec<&'static str>, Option<Error>> {
    inputs
        .iter()
        .map(|input| {
            format(input).ok_or_else(|| Some(Error::new("invalid-request", "Unsupported input")))
        })
        .collect()
}

fn job(inputs: &[PathBuf], formats: &[&str], match_widths: bool) -> serde_json::Value {
    let names: Vec<String> = inputs
        .iter()
        .zip(formats)
        .map(|(path, &format)| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            // The engine goes by the plain ending of a name, so it gets one.
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(format))
            {
                name.into_owned()
            } else {
                format!("{name}.{format}")
            }
        })
        .collect();
    let mut options = json!({"names": names, "reportSourceText": true});
    if match_widths {
        options["imagePageWidthPoints"] = json!(MATCHED_IMAGE_PAGE_WIDTH_POINTS);
    }
    json!({"kind": "images-to-pdf", "options": options})
}

/// What Combine can tell of a file before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    Pages(usize),
    Damaged,
    NeedsPassword,
    /// Too slow, out of reach or not on this computer. That is no fault of the file.
    Unknown,
}

/// Asks the engine's own combine about one file, which writes nothing then. On a worker.
pub fn check(input: &Path, stopped: &dyn Fn() -> bool) -> Checked {
    let inputs = [input.to_owned()];
    let is_online = crate::application::online::is_online_only(input);
    let (false, Ok(formats), Ok(scratch)) = (is_online, input_formats(&inputs), Scratch::create())
    else {
        return Checked::Unknown;
    };
    let mut job = job(&inputs, &formats, false);
    job["options"]["checkOnly"] = json!(true);
    match engine::run_cancellable(&[input], &scratch, job, stopped, |_, _| {}) {
        Ok(checked) => serde_json::from_value(checked.report["pageCount"].clone())
            .map_or(Checked::Unknown, Checked::Pages),
        Err(error) => match classify_input_error(error, &inputs).code.as_str() {
            "needs-password" | "encrypted" => Checked::NeedsPassword,
            "corrupt-xref" | "invalid-request" | "native-failure" => Checked::Damaged,
            _ => Checked::Unknown,
        },
    }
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
    formats: &mut [&'static str],
    stopped: &dyn Fn() -> bool,
    convert: &mut dyn FnMut(Vec<PathBuf>, serde_json::Value) -> Result<(PathBuf, T), Option<Error>>,
) -> Result<(Vec<PathBuf>, Vec<T>), Option<Error>> {
    let mut effective = Vec::with_capacity(inputs.len());
    let mut kept = Vec::new();
    for (at, (input, format)) in inputs.iter().zip(formats).enumerate() {
        if stopped() {
            return Err(None);
        }
        let grants = if matches!(*format, "djvu" | "djv") {
            let revision = engine::file_revision(input)
                .map_err(|e| classify_input_error(e, std::slice::from_ref(input)))?;
            crate::djvu::components(input, revision, stopped)
                .map_err(|error| error.map(|e| named_unless_told(e, inputs, at)))?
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
        *format = "pdf";
        effective.push(named);
        kept.push(holder);
    }
    Ok((effective, kept))
}

fn no_pdf() -> Error {
    Error::new("protocol", "No PDF was produced")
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

pub(super) fn classify_input_error(error: Error, inputs: &[PathBuf]) -> Error {
    // Already classified by conversion. The message can now be a filename.
    if matches!(
        error.code.as_str(),
        "input" | "online-only" | "online-only-part"
    ) {
        return error;
    }
    let error = classify_engine_disk_full(error);
    if inputs.iter().any(|input| {
        crate::application::online::is_online_only_engine_error(input, &error.code, &error.message)
    }) {
        // A provider error identifies no path. An indirect conversion reads
        // the index and all its parts, so the first path is not evidence.
        let [input] = inputs else {
            return Error {
                code: "online-only-part".into(),
                ..error
            };
        };
        return Error::new(
            "online-only",
            input.file_name().unwrap_or_default().to_string_lossy(),
        );
    }
    error
}

/// The input a failed run stopped at, named in its error (`progress` counts the inputs done).
/// A size refusal follows the name on a second line, so the reader learns the size and the limit.
/// System and disk-full failures never blame an innocent input file.
fn named(error: Error, inputs: &[PathBuf], done: u32) -> Error {
    let Some(input) = inputs.get(done as usize) else {
        return classify_engine_disk_full(error);
    };
    let error = classify_input_error(error, std::slice::from_ref(input));
    if matches!(
        error.code.as_str(),
        "temporary-disk-full"
            | "app-disk-full"
            | "disk-full"
            | "online-only"
            | "spawn"
            | "exited"
            | "panic"
            | "protocol"
            | "timeout"
            | "cancelled"
            | "input"
    ) {
        return error;
    }
    if done > 0 || inputs.len() > 1 {
        // The reader gets the name, and the log the cause.
        crate::app_log::error(&format!("could not read one of several files: {error}"));
        let mut message = input
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if error.code == "too-large" {
            message = format!("{message}\n{}", error.message);
        }
        return Error::new("input", message);
    }
    error
}

/// As `named`, but a cause the reader is told in words of its own stays.
pub(super) fn named_unless_told(error: Error, inputs: &[PathBuf], done: usize) -> Error {
    let input = inputs.get(done).map_or(inputs, std::slice::from_ref);
    let error = classify_input_error(error, input);
    if crate::shell::catalog::file_error_key(&error).is_some() {
        return error;
    }
    named(error, inputs, done as u32)
}

pub struct Combined {
    pub output: jobs::Output,
    pub pages: u64,
    pub losses: Vec<FileLoss>,
}

/// What the PDF does not hold in full of one input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLoss {
    pub file: String,
    pub lost: Lost,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lost {
    /// The text of these pages of a DjVu, by its own page numbers.
    Text(Vec<u32>),
    /// Attached files: the list of them is damaged.
    Attachments,
    Calculation,
    Formatting,
    Validation,
    Submit,
    Reset,
    Button,
    Signature,
    Xfa,
    Script,
    Visibility,
    Keystroke,
    Import,
    Field,
    Tags,
}

/// Shared by Combine and the final Insert step, whose input numbers refer
/// to the current document and the PDF being inserted.
pub(crate) fn pdf_losses(report: &serde_json::Value) -> impl Iterator<Item = (usize, Lost)> + '_ {
    let index = |value: &serde_json::Value| usize::try_from(value.as_u64()?).ok();
    let actions = report["disabledActions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(move |entry| {
            let lost = match entry["action"].as_str()? {
                "calculation" => Lost::Calculation,
                "formatting" => Lost::Formatting,
                "validation" => Lost::Validation,
                "submit" => Lost::Submit,
                "reset" => Lost::Reset,
                "button" => Lost::Button,
                "signature" => Lost::Signature,
                "xfa" => Lost::Xfa,
                "script" => Lost::Script,
                "visibility" => Lost::Visibility,
                "keystroke" => Lost::Keystroke,
                "import" => Lost::Import,
                "field" => Lost::Field,
                "tags" => Lost::Tags,
                _ => return None,
            };
            Some((index(&entry["input"])?, lost))
        });
    let damaged = report["damagedAttachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(move |at| Some((index(at)?, Lost::Attachments)));
    actions.chain(damaged)
}

/// The files that lost something, in the order of `inputs`: the DjVu documents of several files, which
/// were converted before (`converted`), and those the engine's `report` names by their place.
fn losses(
    inputs: &[PathBuf],
    converted: Vec<(PathBuf, Vec<u32>)>,
    report: &serde_json::Value,
) -> Vec<FileLoss> {
    // A file given twice has the place of the first.
    let place = |path: &PathBuf| inputs.iter().position(|input| input == path);
    let input = |at: &serde_json::Value| {
        let at = usize::try_from(at.as_u64()?).ok()?;
        inputs.get(at).and_then(place)
    };
    let mut found: Vec<(usize, Lost)> = converted
        .into_iter()
        .filter_map(|(path, pages)| Some((place(&path)?, Lost::Text(pages))))
        .collect();
    for lost in report["sourceTextLost"].as_array().into_iter().flatten() {
        if let Some(input) = input(&lost["input"]) {
            found.push((input, Lost::Text(lost_pages(&lost["pages"]))));
        }
    }
    found.retain(|(_, lost)| *lost != Lost::Text(Vec::new()));
    found.extend(pdf_losses(report).filter_map(|(at, lost)| Some((place(inputs.get(at)?)?, lost))));
    found.sort();
    found.dedup();
    found
        .into_iter()
        .filter_map(|(input, lost)| {
            Some(FileLoss {
                file: file_name(inputs.get(input)?)?,
                lost,
            })
        })
        .collect()
}

pub(crate) fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().into_owned())
}

fn lost_pages(pages: &serde_json::Value) -> Vec<u32> {
    serde_json::from_value(pages.clone()).unwrap_or_default()
}

/// Combine: `inputs` into one PDF through the job supervisor, which `stop` cancels at any point.
/// `None` when it was stopped. A file the engine cannot read is named in the error (code `input`), and
/// nothing is made; every input stays as it was.
pub fn combine(
    supervisor: &Supervisor,
    owner: OwnerId,
    inputs: &[PathBuf],
    match_widths: bool,
    storage: jobs::Storage,
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<Combined, Option<Error>> {
    if stop.stopped() {
        return Err(None);
    }
    if inputs.is_empty() {
        return Err(Some(Error::new("invalid-request", "Unsupported input")));
    }
    let mut formats = input_formats(inputs)?;
    // Each conversion is a job of its own, which `stop` kills and whose output the next start
    // removes if this process dies.
    let mut converted_lost = Vec::new();
    let (effective, _converted) = expand_indirect(
        inputs,
        &mut formats,
        &|| stop.stopped(),
        &mut |files, job| {
            let source = files[0].clone();
            let spec = Spec {
                owner,
                job,
                inputs: files,
                storage: crate::jobs::Storage::Scratch,
            };
            let (output, report) = supervisor.run(spec, stop, &mut |_, _| {})?;
            converted_lost.push((source, lost_pages(&report["sourceTextLostPages"])));
            let output = output.ok_or_else(no_pdf)?;
            Ok((output.path.clone(), output))
        },
    )?;
    if stop.stopped() {
        return Err(None);
    }
    let job = job(&effective, &formats, match_widths);
    let spec = Spec {
        owner,
        job,
        inputs: effective,
        storage,
    };
    let mut done = 0;
    let ran = supervisor.run_with_progress(spec, stop, &mut |event, at| {
        done = event.completed;
        progress(at.expect("images-to-pdf progress"))
    });
    let (output, report) = ran.map_err(|error| error.map(|error| named(error, inputs, done)))?;
    let output = output.ok_or_else(no_pdf)?;
    progress(Progress::opening(inputs.len()));
    let pages = checked(&output.path, &report, &|| stop.stopped()).map_err(|error| {
        if let Some(dir) = output.result_dir() {
            let _ = jobs::checkpoint::waiting::retire(dir);
        }
        (!stop.stopped()).then(|| classify_engine_disk_full(error))
    })?;
    Ok(Combined {
        output,
        pages,
        losses: losses(inputs, converted_lost, &report),
    })
}

#[cfg(test)]
pub fn one_pdf(sources: &[PathBuf]) -> Result<(Option<Scratch>, PathBuf, Vec<FileLoss>), Error> {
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
) -> Result<(Option<Scratch>, PathBuf, Vec<FileLoss>), Option<Error>> {
    let stopped = || stop.stopped();
    let ended = |error: Error| (!stop.stopped()).then(|| classify_engine_disk_full(error));
    if stopped() {
        return Err(None);
    }
    let mut formats = input_formats(sources)?;
    match sources {
        [] => Err(Some(Error::new("invalid-request", "Nothing to insert"))),
        [only] if formats[0] == "pdf" => Ok((None, only.clone(), Vec::new())),
        _ => {
            let mut converted_lost = Vec::new();
            let (effective, _converted) =
                expand_indirect(sources, &mut formats, &stopped, &mut |files, job| {
                    let source = files[0].clone();
                    let scratch = Scratch::create().map_err(|e| Some(super::scratch_error(e)))?;
                    let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                    let result =
                        engine::run_cancellable(&files, &scratch, job, &stopped, |_, _| {})
                            .map_err(ended)?;
                    let pages = lost_pages(&result.report["sourceTextLostPages"]);
                    converted_lost.push((source, pages));
                    let output = result.output.ok_or_else(no_pdf)?;
                    Ok((output, scratch))
                })?;
            let scratch = Scratch::create().map_err(|e| Some(super::scratch_error(e)))?;
            let mut done = 0;
            let mut place = Counter::new(sources.len());
            let mut estimate = Default::default();
            let result = engine::run_reporting(
                &effective.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(&effective, &formats, false),
                &stopped,
                |event| {
                    done = event.completed;
                    progress(place.engine(&event, &mut estimate, Instant::now()))
                },
            )
            .map_err(|error| {
                (!stop.stopped()).then(|| named_unless_told(error, sources, done as usize))
            })?;
            progress(Progress::opening(sources.len()));
            let output = result.output.ok_or_else(no_pdf)?;
            checked(&output, &result.report, &stopped).map_err(ended)?;
            let lost = losses(sources, converted_lost, &result.report);
            Ok((Some(scratch), output, lost))
        }
    }
}

impl PilotEdit {
    /// A new unsaved document of `bytes` in `store`, which Save offers to write as `name`.
    #[cfg(test)]
    pub fn generated_in(store: &Store, name: PathBuf, bytes: &Path) -> Result<PilotEdit, Error> {
        Self::generated_as(store, name, bytes, None)
    }

    pub fn generated_as(
        store: &Store,
        name: PathBuf,
        bytes: &Path,
        id: Option<String>,
    ) -> Result<PilotEdit, Error> {
        Self::from_conversion(store, name, bytes, id, None)
    }

    #[cfg(test)]
    pub(crate) fn viewed_picture(store: &Store, image: &Path, bytes: &Path) -> Result<Self, Error> {
        Self::from_conversion(
            store,
            combined_name(&[image.to_owned()]),
            bytes,
            None,
            Some(&crate::workspace::document::Original {
                protected_pdf: false,
                path: image.to_owned(),
                version: crate::store::witness::path_fact(image)?,
            }),
        )
    }

    /// Only the disposable output belongs to the store. The source stays with its owner.
    pub(crate) fn convert_picture(
        store: &Store,
        image: &Path,
        stop: &Stop,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<(Self, PathBuf), Option<Error>> {
        let grant = crate::application::grant::Grant::acquire(image.to_owned()).map_err(Some)?;
        let original = crate::workspace::document::Original {
            protected_pdf: false,
            path: image.to_owned(),
            version: Some(grant.fact()),
        };
        let input = Scratch::create().map_err(|error| Some(super::scratch_error(error)))?;
        let snapshot = input
            .path()
            .join(image.file_name().ok_or_else(|| Some(no_pdf()))?);
        grant.copy_picture(&snapshot, stop).map_err(Some)?;
        let (scratch, pdf, _) = one_pdf_reporting(&[snapshot], stop, progress)?;
        let _scratch = scratch.ok_or_else(|| Some(no_pdf()))?;
        grant.recheck().map_err(Some)?;
        let name = combined_name(&[image.to_owned()]);
        let edits = Self::from_conversion(store, name.clone(), &pdf, None, Some(&original))
            .map_err(Some)?;
        Ok((edits, name))
    }

    fn from_conversion(
        store: &Store,
        name: PathBuf,
        bytes: &Path,
        id: Option<String>,
        image: Option<&crate::workspace::document::Original>,
    ) -> Result<Self, Error> {
        use crate::store::directory::{Init, Name, Source};
        let file = name
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .ok_or_else(|| Error::new("name", "The document has no file name"))?;
        let directory = if let Some(image) = image {
            // The untouched conversion is the undo baseline, never a publication destination.
            DocumentDirectory::create(
                store,
                Name::Picture(&file, image),
                None,
                Init::Source {
                    source: Source::Move(bytes),
                    imported: true,
                    open_only: false,
                    destination: None,
                },
            )
            .map_err(store_error)?
        } else {
            DocumentDirectory::generated(store, &file, id, bytes).map_err(store_error)?
        };
        let mut edits = PilotEdit::on(name, Some(store.clone()), None);
        edits.unpublished = directory.snapshot().needs_publication();
        *edits.document.hold() = Some(directory);
        Ok(edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pdf_conversion_requests_source_text_report_and_keeps_pdf_passthrough() {
        let request = job(&[PathBuf::from("book.djvu")], &["djvu"], false);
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
    fn the_engine_gets_a_name_with_the_ending_the_window_read() {
        let dir = tempfile::tempdir().unwrap();
        let unnamed = dir.path().join("Invoice 12.2024");
        std::fs::write(&unnamed, b"\xff\xd8\xff\xe0").unwrap();
        let inputs = ["scan.tiff ", "Photo.PNG", "book.djvu\"", "a.pdf"].map(PathBuf::from);
        let names = |inputs: &[PathBuf]| {
            job(inputs, &input_formats(inputs).unwrap(), false)["options"]["names"].take()
        };
        assert_eq!(
            names(&inputs),
            json!(["scan.tiff .tiff", "Photo.PNG", "book.djvu\".djvu", "a.pdf"])
        );
        assert_eq!(
            names(std::slice::from_ref(&unnamed)),
            json!(["Invoice 12.2024.jpg"])
        );
        let paths = std::slice::from_ref(&unnamed);
        let formats = input_formats(paths).unwrap();
        std::fs::remove_file(&unnamed).unwrap();
        assert_eq!(
            job(paths, &formats, false)["options"]["names"],
            json!(["Invoice 12.2024.jpg"])
        );
        // Save proposes the whole name; only an ending the app knows gives way.
        assert_eq!(
            combined_name(std::slice::from_ref(&unnamed)),
            dir.path().join("Invoice 12.2024.pdf")
        );
        assert_eq!(combined_name(&inputs[..1]), PathBuf::from("scan.pdf"));
    }

    #[test]
    fn a_loss_names_each_file_once_in_the_order_given() {
        let inputs = [
            "a/several.djvu",
            "a/photo.png",
            "b/one.djvu",
            "b/one.djvu",
            "c/a.pdf",
        ];
        let inputs = inputs.map(PathBuf::from);
        let report = json!({"sourceTextLost": [
            {"input": 2, "pages": [3, 4]},
            {"input": 3, "pages": [3, 4]},
        ], "damagedAttachments": [4, 9]});
        let converted = vec![(inputs[0].clone(), vec![12])];
        let lost = |file: &str, lost: Lost| FileLoss {
            file: file.into(),
            lost,
        };
        assert_eq!(
            losses(&inputs, converted, &report),
            [
                lost("several.djvu", Lost::Text(vec![12])),
                lost("one.djvu", Lost::Text(vec![3, 4])),
                lost("a.pdf", Lost::Attachments),
            ]
        );
        let kept = vec![(inputs[0].clone(), Vec::new())];
        assert!(losses(&inputs, kept, &json!({"pageCount": 4})).is_empty());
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
        let mapped = named(full, &inputs, 1);
        assert_eq!(mapped.code, "disk-full");
        assert!(
            !mapped.message.contains("innocent.pdf"),
            "disk-full error must not blame the next good input: {}",
            mapped.message
        );
        let explicit_temp = named(
            super::super::scratch_error(std::io::Error::from(std::io::ErrorKind::StorageFull)),
            &inputs,
            1,
        );
        assert_eq!(explicit_temp.code, "temporary-disk-full");
        assert!(matches!(
            explicit_temp.user_reason,
            Some(crate::engine::UserReason::TemporaryDiskFull(_))
        ));

        let crash = named(Error::new("exited", "engine exited"), &inputs, 1);
        assert_eq!(crash.code, "exited");

        // Genuine damaged input still names that input.
        let damaged = named(Error::new("corrupt-xref", "bad xref"), &inputs, 1);
        assert_eq!(damaged.code, "input");
        assert_eq!(damaged.message, "innocent.pdf");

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
        let cloud_err = named(
            Error::new("io", format!("could not read: {recall}")),
            &cloud_inputs,
            1,
        );
        assert_eq!(cloud_err.code, "online-only");
        assert_eq!(cloud_err.message, "remote.pdf");

        // Indirect DjVu component recall failure also classifies as online-only.
        let indirect_err = classify_input_error(
            Error::new("io", format!("component read failed: {recall}")),
            std::slice::from_ref(&cloud),
        );
        assert_eq!(indirect_err.code, "online-only");
        assert_eq!(indirect_err.message, "remote.pdf");

        // The engine has no code of its own for a picture that does not decode.
        let picture = [
            PathBuf::from("a/good.png"),
            PathBuf::from("b/truncated.webp"),
        ];
        let refused = || Error::new("native-failure", "WebP image is not decodable");
        let truncated = named(refused(), &picture, 1);
        assert_eq!(truncated.code, "input");
        assert_eq!(truncated.message, "truncated.webp");
        // After the last input the failure belongs to no file.
        assert_eq!(named(refused(), &picture, 2).code, "native-failure");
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
        let mapped = named(
            Error::new("io", format!("write failed: {enospc}")),
            &inputs,
            1,
        );
        assert_eq!(mapped.code, "disk-full");
        assert!(
            mapped.user_reason.is_none(),
            "unknown-volume engine ENOSPC must not claim TemporaryDiskFull: {mapped:?}"
        );
    }
}
