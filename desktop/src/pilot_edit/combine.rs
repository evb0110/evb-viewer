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

/// Combine: `inputs` into one PDF through the job supervisor, which `stop` cancels at any point.
/// `None` when it was stopped.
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
    let spec = Spec {
        owner,
        job: job(inputs, match_widths),
        inputs: inputs.to_vec(),
        resumable: false,
    };
    let (output, report) = supervisor.run(spec, stop, progress)?;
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
            let result = engine::run(
                &sources.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(sources, false),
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
