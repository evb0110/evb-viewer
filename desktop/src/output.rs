//! Offline output owns its snapshot and destinations. It never moves the document's Save frontier.
pub mod annotations;
pub mod attachments;
pub mod capture;
pub mod djvu_convert;
pub mod docx;
mod extract;
pub use extract::ExtractOptions;
pub mod log_file;
pub mod pdf_copy;
mod printing;
mod publication;
#[cfg(test)]
pub use printing::Warning;
pub use printing::{Direction, Orientation, Paper, PdfLayout, Prepared, Print};
#[cfg(test)]
pub(crate) use publication::tests::{Cut, Interrupted, displaced_original, recover};
pub(crate) use publication::{ExportReceipt, Recovered, pending, settle};

use publication::{Destination, Part};
use std::{
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Tiff,
    MultipageTiff,
    Pdf,
}

/// The folder a dialog proposes for something made from `document`: its own one, or the reader's documents while
/// it has none. The current folder of an app the system started is the top of the disk on macOS.
pub fn folder(document: &Path) -> PathBuf {
    folder_or(document, || dirs::document_dir().or_else(dirs::home_dir))
}

fn folder_or(document: &Path, reader: impl FnOnce() -> Option<PathBuf>) -> PathBuf {
    let own = document.parent().filter(|own| !own.as_os_str().is_empty());
    own.map(Path::to_owned)
        .or_else(reader)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn extension(path: &Path) -> Option<Format> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some(Format::Png),
        "jpg" | "jpeg" => Some(Format::Jpeg),
        "tif" | "tiff" => Some(Format::Tiff),
        "pdf" => Some(Format::Pdf),
        _ => None,
    }
}

impl Format {
    /// A typed image extension selects its encoder. Never redirect an approved path to a
    /// different extension, or put a PDF or multipage TIFF behind an unrelated extension.
    fn resolve(self, path: &Path) -> io::Result<Self> {
        match (self, extension(path)) {
            (Self::MultipageTiff, Some(Self::Tiff)) | (Self::Pdf, Some(Self::Pdf)) => Ok(self),
            (
                Self::Png | Self::Jpeg | Self::Tiff,
                Some(format @ (Self::Png | Self::Jpeg | Self::Tiff)),
            ) => Ok(format),
            _ => Err(crate::store::fsio::invalid(
                "The file extension does not match the export format",
            )),
        }
    }

    // Engine output is one spool. Accept an exact partition in the documented naming scheme,
    // never arbitrary paths, duplicate slices, missing pages or trailing bytes.
    fn parts(
        self,
        report: serde_json::Value,
        size: u64,
        pages: &[u32],
        djvu: bool,
    ) -> io::Result<Vec<Part>> {
        #[derive(serde::Deserialize)]
        struct Report {
            files: Vec<Part>,
        }
        let invalid = || crate::store::fsio::invalid("Invalid export result");
        if size == 0 || pages.is_empty() {
            return Err(invalid());
        }
        if self == Self::Pdf {
            return Ok(vec![Part {
                suffix: String::new(),
                offset: 0,
                length: size,
            }]);
        }
        let Report { files } = serde_json::from_value(report)?;
        if files.is_empty()
            || files.len() > pages.len()
            || (self != Self::MultipageTiff && files.len() != pages.len())
        {
            return Err(invalid());
        }
        let mut end = 0u64;
        for (i, file) in files.iter().enumerate() {
            let suffix = if files.len() == 1 {
                String::new()
            } else if self == Self::MultipageTiff {
                format!("-part-{:03}", i + 1)
            } else if djvu {
                format!("-page-{:03}", pages[i])
            } else {
                format!("-{:03}", i + 1)
            };
            if file.offset != end || file.length == 0 || file.suffix != suffix {
                return Err(invalid());
            }
            end = end.checked_add(file.length).ok_or_else(invalid)?;
        }
        if end != size {
            return Err(invalid());
        }
        Ok(files)
    }
}

#[cfg(test)]
pub(crate) mod tests;

mod snapshot;
use crate::{
    engine::{self, Error},
    jobs::{self, Output, Spec, Stop},
    ocr::session::fill,
    pilot_edit::combine::Lost,
    shell::catalog::{self, Strings},
};
use serde_json::{Value, json};
pub use snapshot::{PreviewSource, Source};
use std::fs;

/// DjVu-to-PDF conversion presets matching Stable (`djvuConvertDialogPresets.ts`, §7):
/// - Compact presets use `compact-djvu-aware` at subsample 4 (small), 2 (balanced/default), 1 (archival).
/// - Advanced direct raster presets use `direct` at subsample 1 (original), 2 (half), 4 (quarter).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum Conversion {
    CompactSmall,
    #[default]
    CompactBalanced,
    CompactArchival,
    Original,
    Half,
    Quarter,
}

impl Conversion {
    pub const COMPACT_ALL: [Self; 3] = [
        Self::CompactSmall,
        Self::CompactBalanced,
        Self::CompactArchival,
    ];
    pub const DIRECT_ALL: [Self; 3] = [Self::Original, Self::Half, Self::Quarter];

    pub fn is_compact(self) -> bool {
        matches!(
            self,
            Self::CompactSmall | Self::CompactBalanced | Self::CompactArchival
        )
    }

    pub fn pdf_strategy(self) -> &'static str {
        if self.is_compact() {
            "compact-djvu-aware"
        } else {
            "direct"
        }
    }

    pub fn subsample(self) -> u32 {
        match self {
            Self::CompactSmall | Self::Quarter => 4,
            Self::CompactBalanced | Self::Half => 2,
            Self::CompactArchival | Self::Original => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CompactSmall => "djvu.convertDialog.compact",
            Self::CompactBalanced => "djvu.convertDialog.sourceDetailCompact",
            Self::CompactArchival => "djvu.convertDialog.fullQuality",
            Self::Original => "djvu.convertDialog.fullQuality",
            Self::Half => "djvu.convertDialog.goodQuality",
            Self::Quarter => "djvu.convertDialog.compact",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::CompactSmall => "djvu.convertDialog.adaptiveSmall",
            Self::CompactBalanced => "djvu.convertDialog.adaptiveText",
            Self::CompactArchival => "scanCleanup.preview.original",
            Self::Original => "scanCleanup.preview.original",
            Self::Half => "djvu.convertDialog.halfResolution",
            Self::Quarter => "djvu.convertDialog.quarterResolution",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Export {
    pub format: Format,
    pub pages: Vec<u32>,
    pub conversion: Conversion,
    pub bookmarks: bool,
}

/// The file an `Export` may write, and the format its extension names.
pub enum Chosen {
    File(Destination, Format),
    Layout(pdf_copy::PdfCopy, PdfLayout),
}

#[derive(Default)]
struct ConversionReport {
    losses: Vec<Lost>,
    signature_warning: bool,
    text_lost: Vec<u32>,
    dpi_clamped: Option<(u32, u32, u32)>,
}

/// Names the pages of a converted DjVu that lost their text. A long list ends in a number.
pub(crate) fn text_lost_message(pages: &[u32], strings: &Strings) -> String {
    const NAMED: usize = 20;
    let mut listed = pages
        .iter()
        .take(NAMED)
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if pages.len() > NAMED {
        listed = fill(
            strings.text("scanCleanup.sourceTextOmittedMorePages"),
            &[
                ("pages", listed),
                ("remaining", (pages.len() - NAMED).to_string()),
            ],
        );
    }
    fill(
        &strings.count("djvu.textLostPages", pages.len()),
        &[("pages", listed)],
    )
}

pub(crate) fn append_conversion_notes(
    summary: &mut String,
    text_lost: &[u32],
    dpi_clamped: Option<(u32, u32, u32)>,
    strings: &Strings,
) {
    if !text_lost.is_empty() {
        summary.push_str(" · ");
        summary.push_str(&text_lost_message(text_lost, strings));
    }
    if let Some((requested, used, page_count)) = dpi_clamped {
        summary.push_str(" · ");
        summary.push_str(&fill(
            strings.text("export.loweredDpi"),
            &[
                ("count", page_count.to_string()),
                ("requested", requested.to_string()),
                ("used", used.to_string()),
            ],
        ));
    }
}

impl ConversionReport {
    fn published(
        self,
        result: Result<Vec<PathBuf>, publication::Failure>,
        stop: &Stop,
        strings: &Strings,
    ) -> Outcome {
        match result {
            Ok(paths) => Outcome::Saved {
                losses: self.losses,
                signature_warning: self.signature_warning,
                paths,
                text_lost: self.text_lost,
                dpi_clamped: self.dpi_clamped,
            },
            Err(publication::Failure::Failed(_)) if stop.stopped() => Outcome::Cancelled,
            Err(failure @ publication::Failure::Kept(..)) => {
                let mut notice = failure.report(strings);
                append_conversion_notes(
                    &mut notice.line,
                    &self.text_lost,
                    self.dpi_clamped,
                    strings,
                );
                Outcome::Warning(notice)
            }
            Err(failure) => Outcome::Warning(failure.report(strings)),
        }
    }
}

pub enum Outcome {
    Saved {
        losses: Vec<Lost>,
        signature_warning: bool,
        paths: Vec<PathBuf>,
        /// The pages of a converted DjVu whose text the PDF does not hold in full.
        text_lost: Vec<u32>,
        dpi_clamped: Option<(u32, u32, u32)>,
    },
    Cancelled,
    Warning(OutputNotice),
}

/// The window and the agent receive the same localized explanation.
#[derive(Clone, Debug)]
pub struct OutputNotice {
    pub line: String,
    pub detail: Option<String>,
}
/// Refuses a file that took the chosen name after the chooser `closed`, while the worker still waited or its drive
/// was slow. Nobody was asked whether to replace it.
pub fn in_time(path: &Path, closed: SystemTime, strings: &Strings) -> Result<(), OutputNotice> {
    if crate::store::witness::came_since(path, closed) {
        let error = crate::store::replace::changed();
        return Err(OutputNotice::selection_failure(path, error, strings));
    }
    Ok(())
}

impl OutputNotice {
    // Only the chooser identifies the path that could not be accessed.
    // Later stages may instead have failed in the recovery journal.
    fn selection_failure(path: &Path, error: io::Error, strings: &Strings) -> Self {
        if crate::application::online::is_online_only_failure(path, &error) {
            return Self::diagnostic(strings.text("errors.file.onlineOnly").to_owned(), error);
        }
        publication::Failure::Failed(error).report(strings)
    }

    fn plain(line: String) -> Self {
        Self { line, detail: None }
    }
    pub(crate) fn diagnostic(line: String, detail: impl std::fmt::Display) -> Self {
        Self {
            line,
            detail: Some(detail.to_string()),
        }
    }
    pub(crate) fn preparation_key(error: Error, fallback: &'static str) -> &'static str {
        crate::app_log::error(&format!("output preparation failed: {error}"));
        match catalog::file_code(&error) {
            "pages" => "print.invalidRange",
            "revision" | "stale-revision" | "file-changed" => "errors.export.documentChanged",
            code => catalog::file_key(code).unwrap_or(fallback),
        }
    }
    fn failed(error: Error, fallback: &'static str, strings: &Strings) -> Self {
        Self::plain(
            strings
                .text(Self::preparation_key(error, fallback))
                .to_owned(),
        )
    }
    pub fn diagnostic_text(&self) -> String {
        self.detail
            .as_ref()
            .map_or_else(|| self.line.clone(), |d| format!("{} · {d}", self.line))
    }
}

impl Format {
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Tiff | Self::MultipageTiff => "tif",
            Self::Pdf => "pdf",
        }
    }

    pub fn status(self) -> &'static str {
        match self {
            Self::Pdf => "djvu.overlayConverting",
            Self::MultipageTiff => "export.statusTiff",
            _ => "export.statusImages",
        }
    }
}

fn run_job(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Output, Value), Error> {
    run_job_named(owner, inputs, job, None, stop, progress)
}

fn run_job_named(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    display_name: Option<String>,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Output, Value), Error> {
    let (output, report) = process_named(owner, inputs, job, display_name, stop, progress)?;
    let output = output.ok_or_else(|| Error::new("output", "Missing engine output"))?;
    Ok((output, report))
}

fn process(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Option<Output>, Value), Error> {
    process_named(owner, inputs, job, None, stop, progress)
}

fn process_named(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    display_name: Option<String>,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Option<Output>, Value), Error> {
    snapshot::check(stop)?;
    jobs::app()?
        .run_named(
            Spec {
                owner,
                inputs,
                job,
                storage: crate::jobs::Storage::Scratch,
            },
            display_name,
            stop,
            progress,
        )
        .map_err(|error| error.unwrap_or_else(|| Error::new("cancelled", "Job stopped")))
}

fn valid_pages(pages: &[u32], total: u32) -> bool {
    !pages.is_empty()
        && pages.len() <= 100_000
        && pages[0] > 0
        && pages.last() <= Some(&total)
        && pages.windows(2).all(|pair| pair[0] < pair[1])
}

impl Export {
    fn conversion_report(&self, report: &Value) -> Result<ConversionReport, Error> {
        let invalid = || Error::new("output", "Invalid conversion report");
        let mut notices = ConversionReport::default();
        if self.format == Format::Pdf {
            // DjVu reports original page numbers even for a sparse selection.
            let lost: Vec<u32> = serde_json::from_value(report["sourceTextLostPages"].clone())
                .map_err(|_| invalid())?;
            if report["pageCount"] != self.pages.len()
                || report["sourceTextNotPreserved"] != !lost.is_empty()
                || lost.windows(2).any(|pair| pair[0] >= pair[1])
                || lost
                    .iter()
                    .any(|page| self.pages.binary_search(page).is_err())
            {
                return Err(invalid());
            }
            notices.text_lost = lost;
        }
        if let Some(limit) = report.get("dpiClamped").filter(|v| !v.is_null()) {
            let number = |key: &str| {
                limit[key]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(invalid)
            };
            let (requested, used, count) = (
                number("requestedDpi")?,
                number("usedDpi")?,
                number("pageCount")?,
            );
            if used >= requested || count as usize > self.pages.len() {
                return Err(invalid());
            }
            notices.dpi_clamped = Some((requested, used, count));
        }
        Ok(notices)
    }

    pub(crate) fn job(&self, format: Format, djvu: bool, components: &[String]) -> Value {
        let mut job = match format {
            Format::Pdf => json!({"kind":"djvu-to-pdf","options":{
                "pdfStrategy": self.conversion.pdf_strategy(),
                "subsample": self.conversion.subsample(),
                "reportSourceText":true, "preserveBookmarks":self.bookmarks,
                "maxOutputBytes":9_999_999_999_u64, "pageNumbers":self.pages, "resumable":false
            }}),
            _ => json!({"kind":"image-export","options":{
                "source": if djvu {"djvu"} else {"pdf"}, "desktop":true, "pageNumbers":self.pages,
                "format":match format {Format::Png=>"png",Format::Jpeg=>"jpeg",Format::Tiff=>"tiff",
                    Format::MultipageTiff=>"multipage-tiff",Format::Pdf=>unreachable!()}
            }}),
        };
        if !components.is_empty() {
            job["options"]["components"] = json!(components);
        }
        job
    }

    /// Approves `path` with the file that is there now. Call it on a worker once the chooser has closed, and
    /// `in_time` after it.
    pub fn choose(
        &self,
        source: &Source,
        path: &Path,
        strings: &Strings,
    ) -> Result<Chosen, OutputNotice> {
        let format = self.format.resolve(path).map_err(|_| {
            OutputNotice::plain(
                strings
                    .text("errors.browser.imageExtensionMismatch")
                    .replace(
                        "{extensions}",
                        match self.format {
                            Format::Pdf => ".pdf",
                            Format::MultipageTiff => ".tif, .tiff",
                            _ => ".png, .jpg, .jpeg, .tif, .tiff",
                        },
                    ),
            )
        })?;
        source
            .approve(path)
            .map(|destination| Chosen::File(destination, format))
            .map_err(|error| OutputNotice::selection_failure(path, error, strings))
    }

    pub fn run(
        &self,
        source: Source,
        chosen: Chosen,
        stop: &Stop,
        strings: &Strings,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Outcome {
        let (destination, format) = match chosen {
            Chosen::File(destination, format) => (destination, format),
            Chosen::Layout(copy, layout) => {
                return self.save_layout(layout, source, copy, stop, strings, progress);
            }
        };
        let prepared = (|| -> Result<_, Error> {
            let djvu = source.components.is_some();
            if !valid_pages(&self.pages, source.total) || (format == Format::Pdf && !djvu) {
                return Err(Error::new("pages", strings.text("print.invalidRange")));
            }
            let snapshot = source.snapshot(stop)?;
            let job = self.job(format, djvu, &snapshot.components);
            let display_name = if format == Format::Pdf {
                None
            } else {
                source
                    .destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            };
            let (mut output, report) = run_job_named(
                source.owner,
                snapshot.inputs,
                job,
                display_name,
                stop,
                progress,
            )?;
            snapshot::check(stop)?;
            let notices = self.conversion_report(&report)?;
            if format == Format::Pdf {
                let count = self.pages.len() as u32;
                if engine::read_page_sizes_cancellable(&output.path, &|| stop.stopped())?.page_count
                    != count
                {
                    return Err(Error::new("output", "Invalid converted PDF"));
                }
                output = optimize(source.owner, output, count, stop)?;
            }
            let parts =
                format.parts(report, fs::metadata(&output.path)?.len(), &self.pages, djvu)?;
            Ok((output, parts, notices))
        })();
        let (output, parts, notices) = match prepared {
            Ok(result) => result,
            Err(error) if stop.stopped() || error.code == "cancelled" => return Outcome::Cancelled,
            Err(error) => {
                let fallback = match format {
                    Format::Pdf => "errors.djvu.convert",
                    Format::MultipageTiff => "errors.export.multiPageTiff",
                    _ => "errors.export.images",
                };
                return Outcome::Warning(OutputNotice::failed(error, fallback, strings));
            }
        };
        let published = destination.publish(source.store.root(), &output.path, &parts, &|| {
            snapshot::check(stop)
        });
        notices.published(published, stop, strings)
    }
}

// BASE optimizeGeneratedPdfForInteraction: best effort, lossless only. Keep the verified
// conversion unless the candidate is smaller, readable, and has the right page count.
fn optimize(owner: u64, output: Output, count: u32, stop: &Stop) -> Result<Output, Error> {
    let candidate = run_job(
        owner,
        vec![output.path.clone()],
        json!({"kind":"pdf-structure","options":{"kind":"lossless-rewrite"}}),
        stop,
        &mut |_, _| {},
    );
    snapshot::check(stop)?;
    if let Ok((candidate, _)) = candidate
        && fs::metadata(&candidate.path).is_ok_and(|m| {
            m.len() > 0 && fs::metadata(&output.path).is_ok_and(|o| m.len() < o.len())
        })
        && engine::read_page_sizes_cancellable(&candidate.path, &|| stop.stopped())
            .is_ok_and(|s| s.page_count == count)
    {
        return Ok(candidate);
    }
    snapshot::check(stop)?;
    Ok(output)
}

impl publication::Failure {
    fn notice(self, strings: &Strings) -> String {
        let report = self.report(strings);
        if let Some(detail) = &report.detail {
            crate::app_log::error(&format!("output publication failed: {detail}"));
        }
        report.line
    }
    fn report(self, strings: &Strings) -> OutputNotice {
        use publication::Failure::*;
        let (reason, detail) = match self {
            Failed(error) => (error, String::new()),
            // Every file was exported, and a version another program wrote meanwhile is beside it.
            Kept(error, copies) if copies.iter().all(|copy| copy.exported) => {
                let lines: Vec<_> = copies.iter().map(|copy| copy.notice(strings)).collect();
                return OutputNotice::diagnostic(lines.join(" "), error);
            }
            Kept(error, copies) => (
                error,
                copies
                    .iter()
                    .map(|copy| copy.notice(strings))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            Unconfirmed(error, pending) => {
                return OutputNotice::diagnostic(
                    format!(
                        "{} {} {}",
                        strings.text("errors.export.completionUnconfirmed"),
                        strings.text("errors.export.restoredOnNextStart"),
                        pending
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    error,
                );
            }
            Recovery(error, pending) => (
                error,
                format!(
                    "{} {}",
                    strings.text("errors.export.restoredOnNextStart"),
                    pending
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        };
        let key = failure_key(&reason);
        OutputNotice::diagnostic(
            format!("{} {detail}", strings.text(key))
                .trim_end()
                .to_owned(),
            reason,
        )
    }
}

fn failure_key(reason: &io::Error) -> &'static str {
    if crate::store::guard::is_whiteboard_refusal(reason) {
        return "errors.export.whiteboardName";
    }
    if reason.kind() == io::ErrorKind::WouldBlock {
        return "errors.export.alreadyRunning";
    }
    match crate::pilot_edit::write_error_code(reason) {
        "file-busy" => "errors.export.fileBusy",
        "permission-denied" => "errors.export.permissionDenied",
        "disk-full" if crate::store::fsio::folder_of(reason).is_some() => "errors.disk.appFull",
        code => catalog::file_key(code).unwrap_or("errors.export.writeFailed"),
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[test]
    fn file_failures_use_the_same_words_across_areas() {
        use crate::ocr::session::{Outcome, outcome};
        let strings = Strings::new(catalog::language("de"));
        let export = "errors.export.writeFailed";
        for (code, common, opening, exporting) in [
            ("disk-full", "errors.disk.full", None, None),
            ("app-disk-full", "errors.disk.appFull", None, None),
            (
                "temporary-disk-full",
                "errors.disk.temporaryFull",
                None,
                None,
            ),
            ("online-only", "errors.file.onlineOnly", None, None),
            (
                "online-only-part",
                "errors.file.partDownloadFailed",
                None,
                None,
            ),
            ("file-busy", "errors.file.busy", None, None),
            (
                "permission-denied",
                "errors.file.accessDenied",
                Some("errors.file.openPermissionDenied"),
                None,
            ),
            (
                "revision",
                "errors.file.changed",
                Some("errors.file.changedWhileOpening"),
                Some("errors.export.documentChanged"),
            ),
            (
                "busy",
                "errors.ocr.createSearchablePdf",
                Some("errors.file.open"),
                Some(export),
            ),
            (
                "unknown",
                "errors.ocr.createSearchablePdf",
                Some("errors.file.open"),
                Some(export),
            ),
        ] {
            let (title, _, lines) = outcome(
                &Outcome::Failed {
                    code: format!("adopt:{code}"),
                    outline: Default::default(),
                },
                &strings,
            );
            assert_eq!(title, strings.text(common), "OCR {code}");
            assert!(lines.is_empty());
            assert_eq!(
                crate::application::open_error_key(code, None),
                opening.unwrap_or(common),
                "open {code}"
            );
            let notice =
                OutputNotice::failed(Error::new(code, "ENGINE_SENTINEL"), export, &strings);
            assert_eq!(
                notice.diagnostic_text(),
                strings.text(exporting.unwrap_or(common)),
                "export {code}"
            );
        }
        for (error, key) in [
            (
                Error::new(
                    "io",
                    if cfg!(windows) {
                        "write (os error 112)"
                    } else {
                        "write (os error 28)"
                    },
                ),
                "errors.disk.full",
            ),
            (
                Error::new("io", "write")
                    .with_reason(crate::engine::UserReason::AppDiskFull(Default::default())),
                "errors.disk.appFull",
            ),
            (
                Error::new("io", "write").with_reason(
                    crate::engine::UserReason::TemporaryDiskFull(Default::default()),
                ),
                "errors.disk.temporaryFull",
            ),
        ] {
            assert_eq!(
                OutputNotice::failed(error, export, &strings).line,
                strings.text(key)
            );
        }
    }

    #[test]
    fn export_failure_classification_matches_save_for_busy_quota_readonly_and_temp_full() {
        assert_eq!(
            failure_key(&io::Error::from(io::ErrorKind::ResourceBusy)),
            "errors.export.fileBusy"
        );
        assert_eq!(
            failure_key(&io::Error::from(io::ErrorKind::ExecutableFileBusy)),
            "errors.export.fileBusy"
        );
        assert_eq!(
            failure_key(&io::Error::from(io::ErrorKind::WouldBlock)),
            "errors.export.alreadyRunning"
        );
        assert_eq!(
            failure_key(&io::Error::from(io::ErrorKind::QuotaExceeded)),
            "errors.disk.full"
        );
        assert_eq!(
            failure_key(&io::Error::from(io::ErrorKind::StorageFull)),
            "errors.disk.full"
        );
        assert_eq!(
            failure_key(&io::Error::from(io::ErrorKind::ReadOnlyFilesystem)),
            "errors.export.permissionDenied"
        );
        #[cfg(windows)]
        for code in [32, 33, 391, 397] {
            assert_eq!(
                failure_key(&io::Error::from_raw_os_error(code)),
                "errors.export.fileBusy"
            );
        }
        #[cfg(unix)]
        assert_ne!(
            failure_key(&io::Error::from_raw_os_error(32)),
            "errors.export.fileBusy"
        );
    }

    #[test]
    fn export_failure_key_distinguishes_app_store_full_disk_from_destination_disk_full() {
        let app_full = crate::store::fsio::name_full_disk(
            std::path::Path::new("/app/store"),
            io::Error::from(io::ErrorKind::StorageFull),
        );
        assert_eq!(failure_key(&app_full), "errors.disk.appFull");
        let denied = crate::store::fsio::at(
            std::path::Path::new("/app/store"),
            io::Error::from(io::ErrorKind::PermissionDenied),
        );
        assert_eq!(failure_key(&denied), "errors.export.permissionDenied");
    }
}
