//! Offline output owns its snapshot and destinations. It never moves the document's Save frontier.
pub mod annotations;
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
pub use printing::{Orientation, Prepared, Print};
#[cfg(test)]
pub(crate) use publication::tests::{Cut, Interrupted};
pub(crate) use publication::{Recovered, recover};

use publication::{Destination, Part};
use std::{
    io,
    path::{Path, PathBuf},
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

fn supported(path: &Path) -> bool {
    extension(path).is_some() || docx::supported(path) || annotations::Form::Text.names(path)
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
mod tests;

mod snapshot;
use crate::{
    engine::{self, Error},
    jobs::{self, Output, Spec, Stop},
    shell::catalog::Strings,
};
use serde_json::{Value, json};
pub use snapshot::Source;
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
            Self::CompactSmall => "djvu.convertDialog.quarterResolution",
            Self::CompactBalanced => "djvu.convertDialog.sourceDetailCompactDescription",
            Self::CompactArchival => "djvu.convertDialog.original",
            Self::Original => "djvu.convertDialog.original",
            Self::Half => "djvu.convertDialog.halfResolution",
            Self::Quarter => "djvu.convertDialog.quarterResolution",
        }
    }
}

pub struct Export {
    pub format: Format,
    pub pages: Vec<u32>,
    pub conversion: Conversion,
    pub bookmarks: bool,
}

/// The file an `Export` may write, and the format its extension names.
pub struct Chosen {
    destination: Destination,
    format: Format,
}

pub enum Outcome {
    Saved {
        paths: Vec<PathBuf>,
        /// The pages of a converted DjVu whose text the PDF does not hold in full.
        text_lost: Vec<u32>,
        dpi_clamped: Option<(u32, u32, u32)>,
        /// Pages whose pictures hold more than the 8 bits per color they were saved with.
        eight_bit_pages: Vec<u32>,
    },
    Cancelled,
    Warning(OutputNotice),
}

/// The localized output notice is distinct from diagnostics and the agent receipt.
#[derive(Clone, Debug)]
pub struct OutputNotice {
    pub line: String,
    pub detail: Option<String>,
    receipt: Option<String>,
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
        Self {
            line,
            detail: None,
            receipt: None,
        }
    }
    fn diagnostic(line: String, detail: impl std::fmt::Display) -> Self {
        Self {
            line,
            detail: Some(detail.to_string()),
            receipt: None,
        }
    }
    fn with_receipt(mut self, receipt: String) -> Self {
        self.receipt = Some(receipt);
        self
    }
    pub fn diagnostic_text(&self) -> String {
        self.detail
            .as_ref()
            .map_or_else(|| self.line.clone(), |d| format!("{} · {d}", self.line))
    }
    pub fn receipt_text(&self) -> String {
        self.receipt.clone().unwrap_or_else(|| self.line.clone())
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

#[cfg(test)]
#[derive(Clone)]
pub(super) struct TestEnv {
    pub(super) supervisor: jobs::Supervisor,
    pub(super) scratch_root: PathBuf,
    pub(super) input_pages: u32,
    pub(super) output_pages: u32,
}

#[cfg(test)]
thread_local! {
    static TEST_ENV: std::cell::RefCell<Option<TestEnv>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, unix))]
pub(super) fn with_test_env<T>(env: TestEnv, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<TestEnv>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ENV.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let previous = TEST_ENV.with(|slot| slot.borrow_mut().replace(env));
    let _reset = Reset(previous);
    run()
}

fn scratch_root() -> Result<PathBuf, Error> {
    #[cfg(test)]
    if let Some(root) = TEST_ENV.with(|slot| slot.borrow().as_ref().map(|e| e.scratch_root.clone()))
    {
        return Ok(root);
    }
    Ok(jobs::Config::for_app()?.root)
}

fn supervisor() -> Result<jobs::Supervisor, Error> {
    #[cfg(test)]
    if let Some(sup) = TEST_ENV.with(|slot| slot.borrow().as_ref().map(|e| e.supervisor.clone())) {
        return Ok(sup);
    }
    Ok(jobs::app()?)
}

fn read_page_sizes(path: &Path, stop: Option<&Stop>) -> Result<engine::PageSizes, Error> {
    #[cfg(test)]
    if let Some((input_pages, output_pages)) = TEST_ENV.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|e| (e.input_pages, e.output_pages))
    }) {
        if let Some(stop) = stop {
            snapshot::check(stop)?;
        }
        let count = if path.file_name() == Some(std::ffi::OsStr::new("input.pdf")) {
            input_pages
        } else {
            output_pages
        };
        let pages: Vec<Value> = (1..=count)
            .map(|page_number| {
                json!({
                    "pageNumber": page_number,
                    "xPoints": 0.0,
                    "yPoints": 0.0,
                    "widthPoints": 612.0,
                    "heightPoints": 792.0,
                    "rotation": 0,
                    "userUnit": 1.0,
                })
            })
            .collect();
        return Ok(serde_json::from_value(json!({
            "pageCount": count,
            "pages": pages,
        }))
        .expect("synthetic page sizes"));
    }
    match stop {
        Some(stop) => {
            let stopped = || stop.stopped();
            engine::read_page_sizes_cancellable(path, &stopped)
        }
        None => engine::read_page_sizes(path),
    }
}

fn run_job(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    display_name: Option<String>,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Output, Value), Error> {
    let (output, report) = process(owner, inputs, job, display_name, stop, progress)?;
    let output = output.ok_or_else(|| Error::new("output", "Missing engine output"))?;
    Ok((output, report))
}

fn run_user_export_job(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    display_name: Option<String>,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Output, Value), Error> {
    snapshot::check(stop)?;
    let (output, report) = supervisor()?
        .run_user_named(
            Spec {
                owner,
                inputs,
                job,
                resumable: false,
            },
            jobs::UserJobKind::Export(stop.run()),
            display_name,
            stop,
            progress,
        )
        .map_err(|error| error.unwrap_or_else(|| Error::new("cancelled", "Job stopped")))?;
    let output = output.ok_or_else(|| Error::new("output", "Missing engine output"))?;
    Ok((output, report))
}

fn process(
    owner: u64,
    inputs: Vec<PathBuf>,
    job: Value,
    display_name: Option<String>,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<(Option<Output>, Value), Error> {
    snapshot::check(stop)?;
    supervisor()?
        .run_background_named(
            Spec {
                owner,
                inputs,
                job,
                resumable: false,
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

    /// Approves `path` with the file that is there now. Call it when the chooser closes.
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
        Destination::select(path, &source.protected(), source.store.root())
            .map(|destination| Chosen {
                destination,
                format,
            })
            .map_err(|error| OutputNotice::selection_failure(path, error, strings))
    }

    fn failed(&self, mut error: Error, strings: &Strings, source: &Path) -> OutputNotice {
        let title = strings.text(match self.format {
            Format::Pdf => "errors.djvu.convert",
            Format::MultipageTiff => "errors.export.multiPageTiff",
            _ => "errors.export.images",
        });
        let line = match error.code.as_str() {
            "pages" => strings.text("export.invalidRange"),
            "revision" => strings.text("errors.export.documentChanged"),
            "online-only" => strings.text("errors.file.onlineOnly"),
            _ if crate::application::online::is_cloud_error_message(&error.message) => {
                strings.text("errors.file.onlineOnly")
            }
            _ => {
                crate::shell::catalog::disk_full_key(&error).map_or(title, |key| strings.text(key))
            }
        };
        let receipt = format!("{title} · {}", error.message);
        let mut line = line.to_owned();
        if let Some((page, detail)) = error
            .message
            .strip_prefix("[page=")
            .and_then(|v| v.split_once("] "))
            && let Ok(page) = page.parse::<u32>()
            && self.pages.contains(&page)
            && let Some(name) = source.file_name()
        {
            line = format!(
                "{line} · {}",
                strings.file_page(&name.to_string_lossy(), Some(page))
            );
            error.message = detail.to_owned();
        }
        OutputNotice::diagnostic(line, error).with_receipt(receipt)
    }

    pub fn run(
        &self,
        source: &Source,
        chosen: Chosen,
        stop: &Stop,
        strings: &Strings,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Outcome {
        let Chosen {
            destination,
            format,
        } = chosen;
        let prepared = (|| -> Result<_, Error> {
            let djvu = source.components.is_some();
            if !valid_pages(&self.pages, source.total) || (format == Format::Pdf && !djvu) {
                return Err(Error::new("pages", strings.text("export.invalidRange")));
            }
            let snapshot = source.snapshot(stop)?;
            let job = self.job(format, djvu, &snapshot.components);
            let display_name = source.display_name();
            let (mut output, report) = run_user_export_job(
                source.owner,
                snapshot.inputs,
                job,
                display_name.clone(),
                stop,
                progress,
            )?;
            snapshot::check(stop)?;
            let mut text_lost = Vec::new();
            if format == Format::Pdf {
                let count = self.pages.len() as u32;
                if report["pageCount"].as_u64() != Some(u64::from(count))
                    || read_page_sizes(&output.path, None)?.page_count != count
                {
                    return Err(Error::new("output", "Invalid converted PDF"));
                }
                text_lost = serde_json::from_value(report["sourceTextLostPages"].clone())
                    .map_err(|_| Error::new("output", "Missing source text status"))?;
                output = optimize(source.owner, output, count, display_name, stop)?;
            }
            let dpi_clamped = report.get("dpiClamped").and_then(|limit| {
                Some((
                    u32::try_from(limit["requestedDpi"].as_u64()?).ok()?,
                    u32::try_from(limit["usedDpi"].as_u64()?).ok()?,
                    u32::try_from(limit["pageCount"].as_u64()?).ok()?,
                ))
            });
            let eight_bit_pages = match report.get("eightBitPages") {
                None => Vec::new(),
                Some(pages) => serde_json::from_value(pages.clone())
                    .map_err(|_| Error::new("output", "Invalid list of 8-bit pages"))?,
            };
            let parts =
                format.parts(report, fs::metadata(&output.path)?.len(), &self.pages, djvu)?;
            Ok((output, parts, text_lost, dpi_clamped, eight_bit_pages))
        })();
        let (output, parts, text_lost, dpi_clamped, eight_bit_pages) = match prepared {
            Ok(result) => result,
            Err(error) if stop.stopped() || error.code == "cancelled" => return Outcome::Cancelled,
            Err(error) => {
                return Outcome::Warning(self.failed(error, strings, &source.destination));
            }
        };
        match destination.publish(source.store.root(), &output.path, &parts, &|| {
            snapshot::check(stop)
        }) {
            Ok(paths) => Outcome::Saved {
                paths,
                text_lost,
                dpi_clamped,
                eight_bit_pages,
            },
            Err(publication::Failure::Failed(_)) if stop.stopped() => Outcome::Cancelled,
            Err(failure) => Outcome::Warning(failure.report(strings)),
        }
    }
}

// BASE optimizeGeneratedPdfForInteraction: best effort, lossless only. Keep the verified
// conversion unless the candidate is smaller, readable, and has the right page count.
fn optimize(
    owner: u64,
    output: Output,
    count: u32,
    display_name: Option<String>,
    stop: &Stop,
) -> Result<Output, Error> {
    let candidate = run_job(
        owner,
        vec![output.path.clone()],
        json!({"kind":"pdf-structure","options":{"kind":"lossless-rewrite"}}),
        display_name,
        stop,
        &mut |_, _| {},
    );
    snapshot::check(stop)?;
    if let Ok((candidate, _)) = candidate
        && fs::metadata(&candidate.path).is_ok_and(|m| {
            m.len() > 0 && fs::metadata(&output.path).is_ok_and(|o| m.len() < o.len())
        })
        && read_page_sizes(&candidate.path, None).is_ok_and(|s| s.page_count == count)
    {
        return Ok(candidate);
    }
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
        "online-only" => "errors.file.onlineOnly",
        "file-busy" => "errors.export.fileBusy",
        "permission-denied" => "errors.export.permissionDenied",
        "disk-full" if crate::store::fsio::folder_of(reason).is_some() => "errors.disk.appFull",
        // An untagged refusal can come from either the recovery journal or the destination.
        "disk-full" => "errors.disk.full",
        _ => "errors.export.writeFailed",
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;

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

        let strings = Strings::default();
        let export = Export {
            format: Format::Png,
            pages: vec![1],
            conversion: Conversion::Original,
            bookmarks: false,
        };
        #[cfg(unix)]
        let enospc = io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = io::Error::from_raw_os_error(112);
        let source = Path::new("scan.pdf");
        let notice = export.failed(
            Error::new("io", format!("write failed: {enospc}")),
            &strings,
            source,
        );
        assert_eq!(notice.line, strings.text("errors.disk.full"));
        let temp_notice = export.failed(
            Error::new("temporary-disk-full", "scratch full"),
            &strings,
            source,
        );
        assert_eq!(temp_notice.line, strings.text("errors.disk.temporaryFull"));
        let app_notice = export.failed(Error::new("app-disk-full", "store full"), &strings, source);
        assert_eq!(app_notice.line, strings.text("errors.disk.appFull"));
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
