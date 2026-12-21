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
const COMBINABLE: [&str; 12] = [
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
    let mut options = json!({"names": names});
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
/// first (`createPdfFileFromInputPaths`), into `scratch`. Other inputs stay as they are.
fn expand_indirect(inputs: &[PathBuf], scratch: &Scratch) -> Result<Vec<PathBuf>, Error> {
    let mut effective = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        if !crate::djvu::is_djvu(input) {
            effective.push(input.clone());
            continue;
        }
        let revision = engine::file_revision(input)?;
        let opened =
            crate::djvu::open(input.clone(), revision, std::time::Duration::from_secs(60))?;
        if opened.grants.is_empty() {
            effective.push(input.clone());
            continue;
        }
        let ids: Vec<&str> = opened
            .grants
            .iter()
            .map(|grant| grant.name.as_str())
            .collect();
        let files: Vec<&Path> = std::iter::once(input.as_path())
            .chain(opened.grants.iter().map(|grant| grant.path.as_path()))
            .collect();
        drop(opened.session);
        let part = Scratch::create()?;
        let result = engine::run(
            &files,
            &part,
            json!({"kind": "djvu-to-pdf", "options": {"components": ids, "resumable": false}}),
        )?;
        let output = result
            .output
            .ok_or_else(|| Error::new("protocol", "DjVu conversion did not produce a PDF"))?;
        let kept = scratch.path().join(format!("indirect-djvu-{index}.pdf"));
        std::fs::copy(&output, &kept)?;
        effective.push(kept);
    }
    Ok(effective)
}

/// The input a failed run stopped at, named in its error (`progress` counts the inputs done).
fn named(error: Error, inputs: &[PathBuf], done: u32) -> Error {
    match inputs.get(done as usize) {
        Some(input) if done > 0 || inputs.len() > 1 => Error {
            code: "input".into(),
            message: input
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        },
        _ => error,
    }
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
    progress: &mut dyn FnMut(u32, u32),
) -> Result<jobs::Output, Option<Error>> {
    if inputs.is_empty() || !inputs.iter().all(|input| combinable(input)) {
        return Err(Some(Error::new("invalid-request", "Unsupported input")));
    }
    let scratch = Scratch::create().map_err(|error| Some(Error::from(error)))?;
    let effective = expand_indirect(inputs, &scratch).map_err(Some)?;
    if stop.stopped() {
        return Err(None);
    }
    let spec = Spec {
        owner,
        job: job(&effective, match_widths),
        inputs: effective,
        resumable: false,
    };
    let mut done = 0;
    let ran = supervisor.run(spec, stop, &mut |d, t| {
        done = d;
        progress(d, t)
    });
    let (output, report) = ran.map_err(|error| error.map(|error| named(error, inputs, done)))?;
    let output = output.ok_or_else(|| Some(Error::new("protocol", "No PDF was produced")))?;
    checked(&output.path, &report).map_err(Some)?;
    Ok(output)
}

/// `sources` as one PDF, for an insertion or an image opened as a document: a single PDF as it is,
/// anything else converted first into scratch that lives as long as the returned holder. On a worker.
pub fn one_pdf(sources: &[PathBuf]) -> Result<(Option<Scratch>, PathBuf), Error> {
    match sources {
        [] => Err(Error::new("invalid-request", "Nothing to insert")),
        [only] if extension(only) == "pdf" => Ok((None, only.clone())),
        _ if !sources.iter().all(|source| combinable(source)) => {
            Err(Error::new("invalid-request", "Unsupported input"))
        }
        _ => {
            let scratch = Scratch::create()?;
            let effective = expand_indirect(sources, &scratch)?;
            let result = engine::run(
                &effective.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(&effective, false),
            )?;
            let output = result
                .output
                .ok_or_else(|| Error::new("protocol", "No PDF was produced"))?;
            checked(&output, &result.report)?;
            Ok((Some(scratch), output))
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
        let mut edits = PilotEdit::new(name, Some(store.clone()));
        edits.unpublished = directory.snapshot().needs_publication();
        *edits.document.directory.lock().unwrap() = Some(directory);
        Ok(edits)
    }
}
