//! Combine Files to PDF and images-to-PDF import (M18 piece 3b, section 9.3 "Images to PDF and
//! combine"), after `pdfConversion.ts` and `openCombinedInputPaths`. The engine's `images-to-pdf` job
//! makes one PDF of PDFs, DjVu documents and images in the order given; the result becomes a new unsaved
//! document (`generated_in`) that opens in a tab of its own, as BASE opens it. Inserting images as pages
//! converts them the same way first (`prepareInsertionSourcePdf`).
use super::{Error, PilotEdit, store_error};
use crate::{
    engine::{self, Scratch},
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
    store::{
        Store,
        directory::{DocumentDirectory, Init, Name, Source},
    },
};
use serde_json::json;
use std::path::{Path, PathBuf};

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
fn checked(output: &Path, report: &serde_json::Value) -> Result<(), Error> {
    let reported = report["pageCount"].as_u64();
    let read = engine::read_page_sizes(output)?.pages.len() as u64;
    if read == 0 || reported != Some(read) {
        return Err(Error::new(
            "protocol",
            "The combined PDF did not reopen as reported",
        ));
    }
    Ok(())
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

fn original_input(mut error: Error, inputs: &[PathBuf]) -> Error {
    if let Some(mut found) = input_failure(&error) {
        let Some(input) = inputs.get(found.input) else {
            return Error::new("protocol", "Invalid combine failure source");
        };
        found.name = input
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let Ok(encoded) = serde_json::to_string(&found) {
            error.message = format!("{INPUT_FAILURE_PREFIX}{encoded}");
        }
    }
    error
}

pub struct Combined {
    pub output: jobs::Output,
    pub source_text_not_preserved: bool,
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
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Combined, Option<Error>> {
    if inputs.is_empty() || !inputs.iter().all(|input| combinable(input)) {
        return Err(Some(Error::new("invalid-request", "Unsupported input")));
    }
    // Each conversion is a job of its own, which `stop` kills and whose output the next start
    // removes if this process dies.
    let mut source_text_not_preserved = false;
    let (effective, _converted) =
        expand_indirect(inputs, &|| stop.stopped(), &mut |files, job| {
            let spec = Spec {
                owner,
                job,
                inputs: files,
                resumable: false,
            };
            let (output, report) = supervisor.run(spec, stop, &mut |_, _| {})?;
            source_text_not_preserved |= report["sourceTextNotPreserved"].as_bool() == Some(true);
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
    let (output, report) = supervisor
        .run(spec, stop, progress)
        .map_err(|error| error.map(|error| original_input(error, inputs)))?;
    let output = output.ok_or_else(no_pdf)?;
    checked(&output.path, &report).map_err(Some)?;
    source_text_not_preserved |= report["sourceTextNotPreserved"].as_bool() == Some(true);
    Ok(Combined {
        output,
        source_text_not_preserved,
    })
}

/// `sources` as one PDF, for an insertion or an image opened as a document: a single PDF as it is,
/// anything else converted first into scratch that lives as long as the returned holder. On a worker.
pub fn one_pdf(sources: &[PathBuf]) -> Result<(Option<Scratch>, PathBuf, bool), Error> {
    match sources {
        [] => Err(Error::new("invalid-request", "Nothing to insert")),
        [only] if extension(only) == "pdf" => Ok((None, only.clone(), false)),
        _ if !sources.iter().all(|source| combinable(source)) => {
            Err(Error::new("invalid-request", "Unsupported input"))
        }
        _ => {
            let mut source_text_not_preserved = false;
            let (effective, _converted) = expand_indirect(sources, &|| false, &mut |files, job| {
                let scratch = Scratch::swept().map_err(Error::from)?;
                let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                let result = engine::run(&files, &scratch, job)?;
                source_text_not_preserved |=
                    result.report["sourceTextNotPreserved"].as_bool() == Some(true);
                let output = result.output.ok_or_else(no_pdf)?;
                Ok((output, scratch))
            })
            .map_err(|error| error.unwrap_or_else(no_pdf))?;
            let scratch = Scratch::swept()?;
            let result = engine::run(
                &effective.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(&effective, false),
            )?;
            let output = result.output.ok_or_else(no_pdf)?;
            checked(&output, &result.report)?;
            source_text_not_preserved |=
                result.report["sourceTextNotPreserved"].as_bool() == Some(true);
            Ok((Some(scratch), output, source_text_not_preserved))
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
        let directory = DocumentDirectory::create(
            store,
            Name::File(&file),
            None,
            Init::Source {
                source: Source::Path(bytes),
                imported: false,
                open_only: false,
                destination: None,
            },
        )
        .map_err(store_error)?;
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
        let (scratch, path, omitted) = one_pdf(std::slice::from_ref(&single_pdf)).unwrap();
        assert!(scratch.is_none());
        assert_eq!(path, single_pdf);
        assert!(!omitted);
    }
}
