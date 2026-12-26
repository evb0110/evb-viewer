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
}

/// Shared by Combine and the final Insert step, whose input numbers refer
/// to the current document and the PDF being inserted.
pub(super) fn pdf_losses(report: &serde_json::Value) -> impl Iterator<Item = (usize, Lost)> + '_ {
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

pub(super) fn file_name(path: &Path) -> Option<String> {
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
    let ended = |error: Error| (!stop.stopped()).then_some(error);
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
                let scratch = Scratch::create().map_err(Error::from)?;
                let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                let result = engine::run_cancellable(&files, &scratch, job, &stopped, |_, _| {})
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
                job(&effective, false),
                &stopped,
                |event| progress(place.engine(&event, Instant::now())),
            )
            .map_err(ended)?;
            progress(place.opening());
            let output = result.output.ok_or_else(no_pdf)?;
            checked(&output, &result.report, &stopped).map_err(ended)?;
            let lost = losses(sources, converted_lost, &result.report);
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
}
