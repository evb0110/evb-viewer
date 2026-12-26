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
    for (input, format) in inputs.iter().zip(formats) {
        if stopped() {
            return Err(None);
        }
        let grants = if matches!(*format, "djvu" | "djv") {
            crate::djvu::components(input, engine::file_revision(input)?, stopped)?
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
        let files = std::iter::once(input.clone())
            .chain(grants.iter().map(|grant| grant.path.clone()))
            .collect();
        let (pdf, holder) = convert(files, job)?;
        // The engine tells a PDF input by its name.
        let named = pdf.with_extension("pdf");
        std::fs::rename(&pdf, &named).map_err(|error| Some(Error::from(error)))?;
        *format = "pdf";
        effective.push(named);
        kept.push(holder);
    }
    Ok((effective, kept))
}

fn no_pdf() -> Error {
    Error::new("protocol", "No PDF was produced")
}

/// The input a failed run stopped at, named in its error (`progress` counts the inputs done).
/// A size refusal follows the name on a second line, so the reader learns the size and the limit.
fn named(error: Error, inputs: &[PathBuf], done: u32) -> Error {
    match inputs.get(done as usize) {
        Some(input) if done > 0 || inputs.len() > 1 => {
            let mut message = input
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if error.code == "too-large" {
                message = format!("{message}\n{}", error.message);
            }
            Error::new("input", message)
        }
        _ => error,
    }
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
/// `None` when it was stopped. A file the engine cannot read is named in the error (code `input`), and
/// nothing is made; every input stays as it was.
pub fn combine(
    supervisor: &Supervisor,
    owner: OwnerId,
    inputs: &[PathBuf],
    match_widths: bool,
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
                resumable: false,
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
        resumable: false,
    };
    let mut done = 0;
    let mut place = Counter::new(inputs.len());
    let ran = supervisor.run_with_progress(spec, stop, &mut |event| {
        done = event.completed;
        progress(place.engine(&event, Instant::now()))
    });
    let (output, report) = ran.map_err(|error| error.map(|error| named(error, inputs, done)))?;
    let output = output.ok_or_else(no_pdf)?;
    progress(place.opening());
    let pages = checked(&output.path, &report, &|| stop.stopped())
        .map_err(|error| (!stop.stopped()).then_some(error))?;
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
    let ended = |error: Error| (!stop.stopped()).then_some(error);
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
                    let scratch = Scratch::create().map_err(Error::from)?;
                    let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                    let result =
                        engine::run_cancellable(&files, &scratch, job, &stopped, |_, _| {})
                            .map_err(ended)?;
                    let pages = lost_pages(&result.report["sourceTextLostPages"]);
                    converted_lost.push((source, pages));
                    let output = result.output.ok_or_else(no_pdf)?;
                    Ok((output, scratch))
                })?;
            let scratch = Scratch::create().map_err(Error::from)?;
            let mut place = Counter::new(sources.len());
            let result = engine::run_reporting(
                &effective.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(&effective, &formats, false),
                &stopped,
                |event| progress(place.engine(&event, Instant::now())),
            )
            .map_err(ended)?;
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
}
