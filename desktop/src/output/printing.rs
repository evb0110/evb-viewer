//! Physical selection precedes imposition. In single/auto, composing the selected
//! pages onto A4 would change the user's original page boxes.
use super::{Conversion, Export, Format, Source, process, run_job, snapshot, valid_pages};
use crate::{
    engine::{self, Error},
    jobs::{Output, Stop},
    layout::ViewMode,
    print,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Print {
    pub layout: ViewMode,
    pub orientation: Orientation,
    /// Scale chosen in the Print dialog (`None` when the reader was not asked).
    /// Counts only where `offers_actual_size`.
    pub actual_size: Option<bool>,
}

/// Keep the backing lease until the helper or spooler consumes the file.
enum Pdf {
    Original(Arc<snapshot::Snapshot>),
    Generated(Output),
    #[cfg(test)]
    Test(PathBuf),
}

impl Pdf {
    fn path(&self) -> &Path {
        match self {
            Self::Original(s) => &s.inputs[0],
            Self::Generated(output) => &output.path,
            #[cfg(test)]
            Self::Test(path) => path,
        }
    }
}

/// One per-page print layout warning remapped to its original 1-based physical page (PR-X03).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub page: u32,
    pub code: String,
    pub reason: Option<String>,
}

/// Remaps `printLayoutFile` warnings from 1-based subset indices back to the
/// caller's original 1-based physical `selected_pages` (PR-X03, matching Stable
/// `remapPrintLayoutReportPages`).
pub(crate) fn remap_warnings(data: &Value, selected_pages: &[u32]) -> Vec<Warning> {
    let Some(items) = data["warnings"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let raw_page = item["pageNumber"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())?;
            let mapped = raw_page
                .checked_sub(1)
                .and_then(|idx| selected_pages.get(idx as usize).copied())
                .unwrap_or(raw_page);
            let code = item["code"]
                .as_str()
                .unwrap_or("annotation-appearance-omitted")
                .to_owned();
            let reason = item["reason"].as_str().map(str::to_owned);
            Some(Warning {
                page: mapped,
                code,
                reason,
            })
        })
        .collect()
}

pub struct Prepared {
    pub attempt: Option<u64>,
    layout: bool,
    actual_size: Option<bool>,
    pdf: Pdf,
    title: PathBuf,
    pub sheets: u32,
    pub omitted: u32,
    pub warnings: Vec<Warning>,
}

impl Prepared {
    #[cfg(test)]
    pub(crate) fn for_test(omitted: u32, warnings: Vec<Warning>) -> Self {
        Self {
            attempt: None,
            layout: false,
            actual_size: None,
            pdf: Pdf::Test(PathBuf::from("test.pdf")),
            title: PathBuf::from("test.pdf"),
            sheets: 1,
            omitted,
            warnings,
        }
    }

    pub fn deliver(
        self,
        printer: Option<String>,
        #[cfg(any(target_os = "linux", windows))] stop: Stop,
        #[cfg(any(target_os = "linux", windows))] parent: print::DialogParent,
        finishing: futures::channel::oneshot::Sender<()>,
    ) -> Result<Value, Error> {
        #[cfg(test)]
        if matches!(self.pdf, Pdf::Test(_)) {
            #[cfg(any(target_os = "linux", windows))]
            let _ = (stop, parent);
            let _ = finishing;
            return Ok(json!({
                "route": "test",
                "printer": printer,
                "confirmed": true,
            }));
        }
        print::deliver_prepared(
            self.pdf.path(),
            self.title,
            printer,
            self.sheets,
            self.layout,
            self.actual_size,
            #[cfg(any(target_os = "linux", windows))]
            stop,
            #[cfg(any(target_os = "linux", windows))]
            parent,
            finishing,
        )
    }
}

impl Source {
    /// Only the snapshot needs the original drive. Return ownership for local composition.
    pub(crate) fn read_for_print<T: Send + 'static>(
        self,
        read: impl FnOnce(&Self) -> Result<T, Error> + Send + 'static,
    ) -> Result<(Self, T), Error> {
        use crate::store::reach;
        let path = self.grant.path.clone();
        let frozen = self.preview.is_some();
        let work = move || read(&self).map(|value| (self, value));
        if frozen {
            // Only recheck the revision. A progress probe would read the original again.
            reach::within(&path, reach::patience_for(&path), work)
        } else {
            reach::while_it_delivers(&path, reach::patience_for(&path), work)
        }
        .ok_or_else(|| Error::new("timeout", "Print source stopped responding"))?
    }
}

impl Print {
    fn names(self) -> (&'static str, &'static str) {
        let layout = match self.layout {
            ViewMode::Single => "single",
            ViewMode::Facing => "facing",
            ViewMode::FacingFirstSingle => "facing-first-single",
        };
        let orientation = match self.orientation {
            Orientation::Auto => "auto",
            Orientation::Portrait => "portrait",
            Orientation::Landscape => "landscape",
        };
        (layout, orientation)
    }
    /// Any other choice makes the engine compose sheets, which are already scaled.
    pub fn offers_actual_size(self) -> bool {
        self.layout == ViewMode::Single && self.orientation == Orientation::Auto
    }
    pub fn at_actual_size(self) -> bool {
        self.actual_size == Some(true) && self.offers_actual_size()
    }
    fn payload(self) -> String {
        let (layout, orientation) = self.names();
        format!("{layout} {orientation}")
    }

    pub fn prepare(
        self,
        source: Source,
        pages: Vec<u32>,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<Prepared, Error> {
        let export = Export {
            format: Format::Pdf,
            pages,
            conversion: Conversion::Original,
            bookmarks: false,
        };
        if !valid_pages(&export.pages, source.total) {
            return Err(Error::new("pages", "Invalid print selection"));
        }
        let (source, snapshot) = source.layout_input(stop)?;
        export
            .compose_pdf(
                &source,
                snapshot,
                Default::default(),
                self.layout,
                self.payload().into(),
                group_budget(usize::try_from(engine::run_budget(1).memory_mb).ok()),
                stop,
                progress,
            )
            .map(|(prepared, _)| Prepared {
                actual_size: self.actual_size.filter(|_| self.offers_actual_size()),
                ..prepared
            })
    }
}

impl Export {
    /// Resolve the original ordinals once. Subsequent layout always sees local pages.
    fn selected_pdf(
        &self,
        source: &Source,
        snapshot: Arc<snapshot::Snapshot>,
        extras: super::ExtractOptions,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Pdf, super::ConversionReport), Error> {
        snapshot::check(stop)?;
        if !valid_pages(&self.pages, source.total) {
            return Err(Error::new("pages", "Invalid print selection"));
        }

        if source.components.is_some() {
            let job = self.job(Format::Pdf, true, &snapshot.components);
            let (output, report) =
                run_job(source.owner, snapshot.inputs.clone(), job, stop, progress)?;
            let notices = self.conversion_report(&report)?;
            return Ok((Pdf::Generated(output), notices));
        }
        if extras.requires_extraction(self.pages.len(), source.total) {
            let (output, losses) = source.selected(&snapshot, &self.pages, extras, stop)?;
            let report = super::ConversionReport {
                losses,
                ..Default::default()
            };
            Ok((Pdf::Generated(output), report))
        } else {
            Ok((Pdf::Original(snapshot), Default::default()))
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Paper {
    #[default]
    Original,
    A4,
    A3,
    Letter,
    Tabloid,
}
impl Paper {
    pub const ALL: [Self; 5] = [
        Self::Original,
        Self::A4,
        Self::A3,
        Self::Letter,
        Self::Tabloid,
    ];
    fn target(self) -> Value {
        let (width, height) = match self {
            Self::Original => return json!("natural"),
            Self::A4 => (210. * 72. / 25.4, 297. * 72. / 25.4),
            Self::A3 => (297. * 72. / 25.4, 420. * 72. / 25.4),
            Self::Letter => (612., 792.),
            Self::Tabloid => (792., 1224.),
        };
        json!({"fixed":{"width":width,"height":height}})
    }
}

/// The order of two pages on one sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
    /// The first page above the second.
    Ttb,
}

impl Direction {
    /// The engine's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
            Self::Ttb => "ttb",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct PdfLayout {
    /// Chosen in Combine Two Pages into One.
    pub combine: bool,
    pub print: Print,
    pub direction: Direction,
    pub paper: Paper,
    pub marks: bool,
    pub extras: super::ExtractOptions,
    pub expected: Option<u32>,
}

impl PdfLayout {
    pub fn groups(self, count: usize) -> grouping::Groups {
        grouping::Groups::new(count, self.print.layout, self.direction == Direction::Rtl)
    }
    pub fn rewrites(self, count: usize, total: u32) -> bool {
        self.imposed() || self.marks || self.extras.requires_extraction(count, total)
    }
    pub fn imposed(self) -> bool {
        self.print.layout != ViewMode::Single || self.paper != Paper::Original
    }
    fn payload(self) -> Value {
        let (mode, orientation) = self.print.names();
        let target = self.paper.target();
        let direction = self.direction.name();
        json!({"choice":"all","viewMode":mode,"direction":direction,"orientation":orientation,"target":target})
    }
}

// The writer has already validated the sheet. A missing raster must not invalidate it.
fn preview_image(
    path: &std::path::Path,
    ordinal: u32,
    page: &engine::PageSize,
    stop: &Stop,
) -> Option<image::RgbaImage> {
    crate::pilot_edit::optimize::render_preview(path, ordinal, page, &|| stop.stopped())
        .ok()
        .filter(|r| !r.partial)
        .map(|r| r.image)
}

use crate::layout::ViewMode as PrintViewMode;
#[path = "../../../packages/contracts/print_groups.rs"]
mod grouping;

type PreviewPage = (u32, Vec<u32>, [f64; 2], Option<image::RgbaImage>);

impl Export {
    pub fn preview_pdf(
        mut self,
        source: &Source,
        snapshot: Arc<snapshot::Snapshot>,
        layout: PdfLayout,
        number: u32,
        stop: &Stop,
    ) -> Result<PreviewPage, Error> {
        let invalid = || Error::new("preview", "Invalid page plan");
        let groups = layout.groups(self.pages.len());
        let total = groups.len as u32;
        let indices = groups
            .at(number.checked_sub(1).ok_or_else(invalid)? as usize)
            .ok_or_else(invalid)?;
        let mut selected: Vec<_> = indices
            .into_iter()
            .flatten()
            .map(|i| self.pages[i])
            .collect();
        selected.sort_unstable();
        let slots = indices.map(|slot| slot.map(|i| usize::from(self.pages[i] != selected[0])));
        // A literal copy must not depend on a stricter subset rewrite just for its preview.
        let ordinal = if !layout.rewrites(self.pages.len(), source.total) {
            number
        } else {
            self.pages = selected;
            1
        };
        let (pdf, _) = self.selected_pdf(source, snapshot, layout.extras, stop, &mut |_, _| {})?;
        if !layout.imposed() && !layout.marks {
            let sizes = engine::read_page_sizes_cancellable(pdf.path(), &|| stop.stopped())?;
            let page = sizes.pages.get(ordinal as usize - 1).ok_or_else(invalid)?;
            let image = preview_image(pdf.path(), ordinal, page, stop);
            let mut size = [
                page.width_points * page.user_unit,
                page.height_points * page.user_unit,
            ];
            if page.rotation.rem_euclid(180) == 90 {
                size.swap(0, 1);
            }
            return Ok((total, vec![self.pages[ordinal as usize - 1]], size, image));
        }
        let mut plan = layout.payload();
        plan["sheet"] = json!([slots, total]);
        plan["previewPage"] = number.into();
        plan["renderPreview"] = true.into();
        let (_, preview) = pdf.compose(source, &self.pages, plan, stop, &mut |_, _| {})?;
        let (sheet, image) = preview.ok_or_else(invalid)?;
        if sheet.output_count != total {
            return Err(invalid());
        }
        Ok((
            total,
            sheet
                .placements
                .iter()
                .map(|p| self.pages[p.page as usize - 1])
                .collect(),
            [sheet.width, sheet.height],
            image,
        ))
    }

    pub fn prepare_layout(
        &self,
        layout: PdfLayout,
        source: Source,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<Prepared, Error> {
        let (source, snapshot) = source.layout_input(stop)?;
        self.compose_layout(snapshot, layout, &source, stop, progress)
            .map(|(prepared, _)| prepared)
    }

    fn compose_layout(
        &self,
        snapshot: Arc<snapshot::Snapshot>,
        layout: PdfLayout,
        source: &Source,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Prepared, super::ConversionReport), Error> {
        self.compose_layout_with_budget(
            snapshot,
            layout,
            source,
            group_budget(usize::try_from(engine::run_budget(1).memory_mb).ok()),
            stop,
            progress,
        )
    }

    fn compose_layout_with_budget(
        &self,
        snapshot: Arc<snapshot::Snapshot>,
        layout: PdfLayout,
        source: &Source,
        budget: u64,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Prepared, super::ConversionReport), Error> {
        let payload = if layout.imposed() || layout.marks {
            layout.payload()
        } else {
            json!("single auto")
        };
        let (mut prepared, report) = self.compose_pdf(
            source,
            snapshot,
            layout.extras,
            layout.print.layout,
            payload,
            budget,
            stop,
            progress,
        )?;
        if layout.expected.is_some_and(|n| n != prepared.sheets) {
            return Err(Error::new("protocol", "Unexpected output count"));
        }
        prepared.layout = true;
        if prepared.omitted > 0 {
            return Err(Error::new(
                "omitted",
                prepared.warnings.first().map_or(0, |w| w.page),
            ));
        }
        Ok((prepared, report))
    }

    #[allow(clippy::too_many_arguments)]
    fn compose_pdf(
        &self,
        source: &Source,
        snapshot: Arc<snapshot::Snapshot>,
        extras: super::ExtractOptions,
        mode: ViewMode,
        payload: Value,
        budget: u64,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Prepared, super::ConversionReport), Error> {
        snapshot::check(stop)?;
        if !valid_pages(&self.pages, source.total) {
            return Err(Error::new("pages", "Invalid print selection"));
        }
        let invalid = || Error::new("protocol", "Incomplete print layout");
        let groups = grouping::Groups::new(self.pages.len(), mode, payload["direction"] == "rtl");
        let total_sheets = groups.len;
        let grouped =
            payload != "single auto" && payload["renderPreview"] != true && total_sheets > 1;
        let (pdf, report, expected, local) = if grouped
            && source.components.is_none()
            && fs::metadata(&snapshot.inputs[0])?.len() > budget
        {
            (
                Pdf::Original(snapshot),
                Default::default(),
                source.total,
                None,
            )
        } else {
            let (pdf, report) = self.selected_pdf(source, snapshot, extras, stop, progress)?;
            if !grouped || fs::metadata(pdf.path())?.len() <= budget {
                return Ok((
                    pdf.compose(source, &self.pages, payload, stop, progress)?.0,
                    report,
                ));
            }
            let pages: Vec<u32> = (1..=self.pages.len() as u32).collect();
            (pdf, report, pages.len() as u32, Some(pages))
        };
        let (input, source_pages) = (pdf.path(), local.as_deref().unwrap_or(&self.pages));
        if page_count(input, stop)? != expected {
            return Err(Error::new(
                "revision",
                "The document changed. Nothing was written.",
            ));
        }
        let bytes = fs::metadata(input)?.len().max(1);
        let mut step = ((total_sheets as u128 * budget as u128) / bytes as u128)
            .clamp(1, total_sheets as u128) as usize;
        let (mut sheet, mut omitted, mut warnings, mut parts) = (0, 0u32, Vec::new(), Vec::new());
        let mut quiet = |_, _| {};
        while sheet < total_sheets {
            snapshot::check(stop)?;
            let mut n = step.min(total_sheets - sheet);
            let (end, range, chunk) = loop {
                let end = sheet + n;
                let range = sheet_page_range(&groups, sheet, end);
                let pages = &source_pages[range.clone()];
                let job = json!({"kind":"pdf-operation","options":{"operation":"extractPages","pages":pages,"payload":{"includeAttachments":false,"includeMetadata":false}}});
                let (chunk, _) =
                    run_job(source.owner, vec![input.to_owned()], job, stop, &mut quiet)?;
                snapshot::check(stop)?;
                if page_count(&chunk.path, stop)? != pages.len() as u32 {
                    return Err(Error::new(
                        "extract",
                        "The new PDF did not reopen as expected",
                    ));
                }
                if fs::metadata(&chunk.path)?.len() <= budget || n == 1 {
                    break (end, range, chunk);
                }
                n = (n / 2).max(1);
                step = n;
            };
            let count = (end - sheet) as u32;
            let (prepared, _) = Pdf::Generated(chunk).compose(
                source,
                &self.pages[range.clone()],
                group_payload(&payload, mode, sheet),
                stop,
                &mut quiet,
            )?;
            let (Pdf::Generated(composed), true) = (prepared.pdf, prepared.sheets == count) else {
                return Err(invalid());
            };
            omitted = omitted.saturating_add(prepared.omitted);
            warnings.extend(prepared.warnings.into_iter().take(32 - warnings.len()));
            parts.push((composed, count));
            if parts.len() >= 32 {
                fold_parts(source.owner, &mut parts, stop)?;
            }
            sheet = end;
            progress(range.end as u32, self.pages.len() as u32);
        }
        fold_parts(source.owner, &mut parts, stop)?;
        let (merged, sheets) = parts.pop().ok_or_else(invalid)?;
        snapshot::check(stop)?;
        Ok((
            Prepared {
                attempt: None,
                layout: true,
                actual_size: None,
                pdf: Pdf::Generated(merged),
                title: source.destination.clone(),
                sheets,
                omitted,
                warnings,
            },
            report,
        ))
    }

    pub(super) fn save_layout(
        &self,
        layout: PdfLayout,
        source: Source,
        copy: super::pdf_copy::PdfCopy,
        stop: &Stop,
        strings: &crate::shell::catalog::Strings,
        progress: &mut dyn FnMut(u32, u32),
    ) -> super::Outcome {
        let result = (|| {
            let (source, snapshot) = source.layout_input(stop)?;
            let warn = (layout.rewrites(self.pages.len(), source.total)
                || snapshot.edited
                || !source.originals.is_empty())
                && snapshot.signature_warning(stop)?;
            if layout.imposed() || layout.marks {
                let (prepared, mut report) =
                    self.compose_layout(snapshot, layout, &source, stop, progress)?;
                report.signature_warning = warn;
                // Composed sheets are already described as non-editable.
                report.losses.clear();
                Ok((prepared.pdf, report))
            } else {
                let (file, mut report) =
                    self.selected_pdf(&source, snapshot, layout.extras, stop, progress)?;
                report.signature_warning = warn;
                let count = page_count(file.path(), stop)?;
                if count as usize != self.pages.len() || layout.expected.is_some_and(|n| n != count)
                {
                    return Err(Error::new("protocol", "Unexpected output count"));
                }
                Ok((file, report))
            }
        })();
        match result {
            Ok((pdf, report)) => report.published(
                copy.publish(stop, pdf.path())
                    .map(|file| (vec![file.path], file.lost_rights)),
                stop,
                strings,
            ),
            Err(e) if stop.stopped() || e.code == "cancelled" => super::Outcome::Cancelled,
            Err(e) if e.code == "omitted" => {
                let key = if layout.combine {
                    "print.missingCombined"
                } else {
                    "print.missing"
                };
                super::Outcome::Warning(super::OutputNotice::plain(
                    strings.text(key).replace("{page}", &e.message),
                ))
            }
            Err(e) => {
                super::Outcome::Warning(super::OutputNotice::failed(e, "print.planFailed", strings))
            }
        }
    }
}

/// Target size for one composed-print group: half the shared operation memory
/// rule so chunks stay comfortably below `printLayoutFile`'s load limit.
fn group_budget(memory_mb: Option<usize>) -> u64 {
    (crate::ledger::operation_bytes(memory_mb) / 2).max(1)
}

fn page_count(path: &Path, stop: &Stop) -> Result<u32, Error> {
    Ok(engine::read_page_sizes_cancellable(path, &|| stop.stopped())?.page_count)
}

fn sheet_page_range(groups: &grouping::Groups, start: usize, end: usize) -> std::ops::Range<usize> {
    let first = groups
        .at(start)
        .into_iter()
        .flatten()
        .flatten()
        .min()
        .unwrap_or(0);
    let last = end
        .checked_sub(1)
        .filter(|&last| last >= start)
        .and_then(|last| groups.at(last))
        .into_iter()
        .flatten()
        .flatten()
        .max()
        .map_or(first, |index| index + 1);
    first..last
}

fn group_payload(payload: &Value, mode: ViewMode, start_sheet: usize) -> Value {
    if mode != ViewMode::FacingFirstSingle || start_sheet == 0 {
        return payload.clone();
    }
    match payload {
        Value::String(text) => Value::String(text.replacen("facing-first-single ", "facing ", 1)),
        Value::Object(map) => {
            let mut map = map.clone();
            map.insert("viewMode".into(), json!("facing"));
            Value::Object(map)
        }
        other => other.clone(),
    }
}

fn fold_parts(owner: u64, parts: &mut Vec<(Output, u32)>, stop: &Stop) -> Result<(), Error> {
    if parts.len() <= 1 {
        return Ok(());
    }
    let expected: u32 = parts.iter().map(|(_, n)| *n).sum();
    let inputs: Vec<_> = parts.drain(..).map(|(output, _)| output).collect();
    let paths = inputs.iter().map(|output| output.path.clone()).collect();
    let job = json!({"kind": "pdf-operation", "options": {"operation": "mergePages"}});
    let (output, report) = run_job(owner, paths, job, stop, &mut |_, _| {})?;
    snapshot::check(stop)?;
    if report["bytes"] != fs::metadata(&output.path)?.len()
        || report["pageCount"] != expected
        || page_count(&output.path, stop)? != expected
    {
        return Err(Error::new("protocol", "Incomplete print layout"));
    }
    parts.push((output, expected));
    Ok(())
}

type SheetPreview = (engine::PreviewSheet, Option<image::RgbaImage>);

impl Pdf {
    fn compose(
        self,
        source: &Source,
        selected_pages: &[u32],
        payload: Value,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Prepared, Option<SheetPreview>), Error> {
        let count = selected_pages.len() as u32;
        let allow_original = payload == "single auto";
        let job = json!({"kind":"pdf-operation","options":{"operation":"printLayoutFile","payload":payload}});
        let (output, report) = process(
            source.owner,
            vec![self.path().to_owned()],
            job,
            stop,
            progress,
        )?;
        snapshot::check(stop)?;
        let invalid = || Error::new("protocol", "Incomplete print layout");
        let omitted = report["data"]["omittedAnnotationCount"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(invalid)?;
        let warnings = remap_warnings(&report["data"], selected_pages);
        let pdf = match output {
            Some(file) if report["bytes"] == fs::metadata(&file.path)?.len() => {
                Pdf::Generated(file)
            }
            None if allow_original && report["bytes"] == 0 => self,
            _ => return Err(invalid()),
        };
        let sizes = engine::read_page_sizes_cancellable(pdf.path(), &|| stop.stopped())?;
        let (sheets, preview) = engine::layout_result(&report, &sizes, count, &payload)?;
        let preview =
            preview.map(|sheet| (sheet, preview_image(pdf.path(), 1, &sizes.pages[0], stop)));
        snapshot::check(stop)?;
        progress(count, count);
        Ok((
            Prepared {
                attempt: None,
                layout: !allow_original,
                actual_size: None,
                pdf,
                title: source.destination.clone(),
                sheets,
                omitted,
                warnings,
            },
            preview,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn save_and_print_use_preview_bytes_when_the_file_fact_is_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("book.pdf");
        let bytes = super::super::tests::pdf_with_attachments_and_metadata();
        fs::write(&path, &bytes).unwrap();
        let source = super::super::tests::local_source(&root, path.clone());
        let stop = Stop::default();
        let mut preview = super::super::PreviewSource::default();
        let request = Export {
            format: Format::Pdf,
            pages: vec![1, 2],
            conversion: Conversion::Original,
            bookmarks: false,
        };
        let layout = PdfLayout::default();
        let (mut source, frozen) = preview.read(source, &stop).unwrap();
        let (_, _, size, _) = request
            .clone()
            .preview_pdf(&source, frozen, layout, 1, &stop)
            .unwrap();
        assert_eq!(size, [200., 200.]);
        let time = path.metadata().unwrap().modified().unwrap();
        let changed = String::from_utf8(bytes.clone())
            .unwrap()
            .replace("200 200", "300 300");
        assert_eq!(bytes.len(), changed.len());
        fs::write(&path, &changed).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        source.grant.recheck().unwrap();
        let dest = root.join("saved.pdf");
        let strings = crate::shell::catalog::Strings::default();
        let copy = source
            .choose_copy(std::time::SystemTime::now(), dest.clone(), &strings)
            .unwrap();
        preview.hand_over(&mut source);
        let print = request
            .prepare_layout(layout, source.clone(), &stop, &mut |_, _| {})
            .unwrap();
        let sizes = engine::read_page_sizes(print.pdf.path()).unwrap();
        assert_eq!(sizes.pages[0].width_points, 200.);
        assert!(matches!(
            request.save_layout(
                layout,
                source.clone(),
                copy,
                &stop,
                &strings,
                &mut |_, _| {}
            ),
            super::super::Outcome::Saved { .. }
        ));
        assert_eq!(fs::read(dest).unwrap(), bytes);
        assert_eq!(fs::read(path).unwrap(), changed.as_bytes());
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn literal_preview_uses_the_actual_page_without_strict_extraction() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("book.pdf");
        // The page sizes are readable, but the second page cannot be extracted
        // because its annotations are not an array.
        let bytes = super::super::tests::two_page_pdf("/MediaBox [0 0 100 300] /Annots 42");
        fs::write(&path, &bytes).unwrap();
        let source = super::super::tests::local_source(&root, path.clone());
        let strings = crate::shell::catalog::Strings::default();
        let stop = Stop::default();
        let request = |pages| Export {
            format: Format::Pdf,
            pages,
            conversion: Conversion::Original,
            bookmarks: false,
        };
        let layout = PdfLayout::default();
        for (n, size) in [(1, [200., 200.]), (2, [100., 300.])] {
            let (count, pages, actual, _) = request(vec![1, 2])
                .preview_pdf(
                    &source,
                    source.snapshot(&Stop::default()).unwrap().into(),
                    layout,
                    n,
                    &stop,
                )
                .unwrap();
            assert_eq!((count, pages, actual), (2, vec![n], size));
        }
        let dest = root.join("copy.pdf");
        let copy = source
            .choose_copy(std::time::SystemTime::now(), dest.clone(), &strings)
            .unwrap();
        assert!(matches!(
            request(vec![1, 2]).save_layout(
                layout,
                source.clone(),
                copy,
                &stop,
                &strings,
                &mut |_, _| {}
            ),
            super::super::Outcome::Saved { .. }
        ));
        assert_eq!(fs::read(dest).unwrap(), bytes);
        let error = request(vec![2])
            .preview_pdf(
                &source,
                source.snapshot(&Stop::default()).unwrap().into(),
                layout,
                1,
                &stop,
            )
            .expect_err("a strict subset rewrite must reject malformed annotations");
        assert!(error.message.contains("Annots"), "{}", error.message);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn export_pdf_respects_each_all_page_omission() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("book.pdf");
        fs::write(
            &path,
            super::super::tests::pdf_with_attachments_and_metadata(),
        )
        .unwrap();
        let source = super::super::tests::local_source(&root, path);
        let strings = crate::shell::catalog::Strings::default();
        for (include_attachments, include_metadata) in [(false, true), (true, false)] {
            let destination = root.join(format!("selection-{include_metadata}.pdf"));
            let copy = source
                .choose_copy(std::time::SystemTime::now(), destination.clone(), &strings)
                .unwrap();
            let request = Export {
                format: Format::Pdf,
                pages: vec![1, 2],
                conversion: Conversion::Original,
                bookmarks: false,
            };
            let layout = PdfLayout {
                extras: super::super::ExtractOptions {
                    include_attachments,
                    include_metadata,
                },
                ..Default::default()
            };
            assert!(matches!(
                request.save_layout(
                    layout,
                    source.clone(),
                    copy,
                    &Stop::default(),
                    &strings,
                    &mut |_, _| {}
                ),
                super::super::Outcome::Saved { .. }
            ));
            let catalog = engine::read_pdf_catalog(&destination).unwrap();
            assert_eq!(
                (catalog.has_attachments, catalog.has_metadata),
                (include_attachments, include_metadata)
            );
        }
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn export_pdf_late_cancel_keeps_recovery_warning() {
        use crate::store::drill::testing;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = super::super::tests::fixture_source(&root, "release/packaged-core-smoke.pdf");
        let strings = crate::shell::catalog::Strings::default();
        let destination = root.join("copy.pdf");
        fs::write(&destination, b"original").unwrap();
        let copy = source
            .choose_copy(std::time::SystemTime::now(), destination, &strings)
            .unwrap();
        let request = Export {
            pages: vec![1, 2],
            format: Format::Pdf,
            conversion: Conversion::Original,
            bookmarks: false,
        };
        let stop = Stop::default();
        let stopping = stop.clone();
        testing::on("export-installed", move || {
            stopping.stop();
            Err(std::io::Error::other("late stop"))
        });
        testing::on("export-restore", || {
            Err(std::io::Error::other("cannot restore"))
        });
        let result = request.save_layout(
            PdfLayout::default(),
            source.clone(),
            copy,
            &stop,
            &strings,
            &mut |_, _| {},
        );
        testing::clear();
        assert!(
            matches!(result,super::super::Outcome::Warning(warning) if warning.line.contains("copy.pdf"))
        );
    }

    #[test]
    fn print_warnings_remap_subset_indices_to_original_physical_pages() {
        let data = json!({
            "omittedAnnotationCount": 2,
            "warnings": [
                {"code": "annotation-appearance-omitted", "pageNumber": 1, "reason": "unsupported-widget"},
                {"code": "annotation-appearance-omitted", "pageNumber": 2, "reason": "missing-ap"}
            ]
        });
        let warnings = remap_warnings(&data, &[3, 7, 11]);
        assert_eq!(
            warnings,
            vec![
                Warning {
                    page: 3,
                    code: "annotation-appearance-omitted".into(),
                    reason: Some("unsupported-widget".into()),
                },
                Warning {
                    page: 7,
                    code: "annotation-appearance-omitted".into(),
                    reason: Some("missing-ap".into()),
                },
            ]
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn guarded_pdf_copy_keeps_source_and_replaced_destination() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = super::super::tests::fixture_source(&root, "release/packaged-core-smoke.pdf");
        let before = fs::read(&source.destination).unwrap();
        let strings = crate::shell::catalog::Strings::default();
        let destination = root.join("sheet.pdf");
        let request = || Export {
            pages: vec![1, 2],
            format: Format::Pdf,
            conversion: Conversion::Original,
            bookmarks: false,
        };
        let mut layout = PdfLayout::default();
        layout.print.layout = ViewMode::Facing;
        layout.direction = Direction::Rtl;
        let (count, pages, _, image) = request()
            .preview_pdf(
                &source,
                source.snapshot(&Stop::default()).unwrap().into(),
                layout,
                1,
                &Stop::default(),
            )
            .unwrap();
        assert_eq!((count, pages), (1, vec![2, 1]));
        let choose = || {
            source
                .choose_copy(std::time::SystemTime::now(), destination.clone(), &strings)
                .unwrap()
        };
        let save = |copy, stop: &Stop| {
            request().save_layout(layout, source.clone(), copy, stop, &strings, &mut |_, _| {})
        };
        assert!(matches!(
            save(choose(), &Stop::default()),
            super::super::Outcome::Saved { .. }
        ));
        let sizes = engine::read_page_sizes(&destination).unwrap();
        assert_eq!(sizes.page_count, 1);
        let raster =
            crate::pilot_edit::optimize::render_preview(&destination, 1, &sizes.pages[0], &|| {
                false
            })
            .unwrap();
        assert_eq!(image.unwrap(), raster.image);
        let copy = choose();
        fs::write(&destination, b"replacement").unwrap();
        assert!(matches!(
            save(copy, &Stop::default()),
            super::super::Outcome::Warning(_)
        ));
        let stop = Stop::default();
        stop.stop();
        assert!(matches!(
            save(choose(), &stop),
            super::super::Outcome::Cancelled
        ));
        assert_eq!(fs::read(destination).unwrap(), b"replacement");
        assert_eq!(fs::read(&source.destination).unwrap(), before);
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn a_print_finishes_from_the_snapshot_after_the_original_drive_disappears() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = super::super::tests::fixture_source(&root, "release/packaged-core-smoke.pdf");
        let stop = Stop::default();
        let pages: Vec<_> = (1..=source.total).collect();
        let export = Export {
            format: Format::Pdf,
            pages,
            conversion: Conversion::Original,
            bookmarks: false,
        };
        let (source, snapshot) = source.layout_input(&stop).unwrap();
        let (pdf, _) = export
            .selected_pdf(&source, snapshot, Default::default(), &stop, &mut |_, _| {})
            .unwrap();
        fs::remove_file(&source.grant.path).unwrap();
        let _silent = crate::store::reach::drills::Dead::in_reads(&source.grant.path);
        let (prepared, _) = pdf
            .compose(
                &source,
                &export.pages,
                Print::default().payload().into(),
                &stop,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(prepared.sheets, source.total);
        assert!(prepared.pdf.path().is_file());
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn preview_pixels_match_the_written_spread() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = super::super::tests::fixture_source(&root, "release/packaged-core-smoke.pdf");
        let before = fs::read(&source.destination).unwrap();
        let stop = Stop::default();
        let compose = |payload| {
            Pdf::Original(source.snapshot(&stop).unwrap().into())
                .compose(&source, &[1, 2], payload, &stop, &mut |_, _| {})
                .unwrap()
        };
        let mut plan = json!({"choice":"all","viewMode":"facing","direction":"rtl","orientation":"auto","target":"natural"});
        let (book, _) = compose(plan.clone());
        plan["renderPreview"] = true.into();
        plan["previewPage"] = 1.into();
        let (_, preview) = compose(plan);
        let (sheet, image) = preview.unwrap();
        let image = image.unwrap();
        assert_eq!(
            sheet.placements.iter().map(|p| p.page).collect::<Vec<_>>(),
            [2, 1]
        );
        let sizes = engine::read_page_sizes(book.pdf.path()).unwrap();
        let rendered = crate::pilot_edit::optimize::render_preview(
            book.pdf.path(),
            1,
            &sizes.pages[0],
            &|| false,
        )
        .unwrap();
        assert!(!rendered.partial);
        assert!(image.pixels().any(|p| p.0[0] < 180));
        assert!(rendered.image == image);
        assert_eq!(fs::read(&source.destination).unwrap(), before);
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn selections_preserve_geometry_and_composed_sheets_have_the_chosen_orientation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut inputs = Vec::new();
        for fixture in [
            "release/packaged-core-smoke.pdf",
            "djvu/sources/mixed-dpi.djvu",
        ] {
            let prepare = |layout, orientation, pages| {
                let source = super::super::tests::fixture_source(&root, fixture);
                Print {
                    layout,
                    orientation,
                    ..Default::default()
                }
                .prepare(source, pages, &Stop::default(), &mut |_, _| {})
                .unwrap()
            };
            let natural = prepare(ViewMode::Single, Orientation::Auto, vec![1, 2]);
            assert!(!natural.layout);
            let pair = engine::read_page_sizes(natural.pdf.path()).unwrap();
            assert_eq!(pair.page_count, 2);
            for n in [1, 2] {
                let selected = prepare(ViewMode::Single, Orientation::Auto, vec![n]);
                let one = engine::read_page_sizes(selected.pdf.path()).unwrap();
                assert_eq!(one.page_count, 1);
                let reference = &pair.pages[n as usize - 1];
                assert!((one.pages[0].width_points - reference.width_points).abs() < 0.01);
                assert!((one.pages[0].height_points - reference.height_points).abs() < 0.01);
            }
            for (layout, orientation, expected) in [
                (ViewMode::FacingFirstSingle, Orientation::Landscape, 2),
                (ViewMode::Facing, Orientation::Portrait, 1),
            ] {
                let output = prepare(layout, orientation, vec![1, 2]);
                assert!(output.layout);
                let sizes = engine::read_page_sizes(output.pdf.path()).unwrap();
                assert_eq!(sizes.page_count, expected);
                assert!(
                    sizes
                        .pages
                        .iter()
                        .all(|p| (p.width_points > p.height_points)
                            == (orientation == Orientation::Landscape))
                );
            }
            inputs.push(natural.pdf.path().to_owned());
        }
        crate::jobs::cleanup_done();
        assert!(inputs.iter().all(|path| !path.exists()));
    }

    #[test]
    fn group_plan_maps_sheets_and_payloads() {
        assert_eq!(group_budget(None), 256 << 20);
        assert_eq!(group_budget(Some(512)), 64 << 20);
        assert_eq!(group_budget(Some(1024)), 128 << 20);
        assert_eq!(group_budget(Some(8192)), 1024 << 20);

        let range = |count, mode, rtl, start, end| {
            let groups = grouping::Groups::new(count, mode, rtl);
            sheet_page_range(&groups, start, end)
        };
        assert_eq!(range(5, ViewMode::Single, false, 1, 4), 1..4);
        for rtl in [false, true] {
            assert_eq!(range(5, ViewMode::Facing, rtl, 0, 2), 0..4);
            assert_eq!(range(5, ViewMode::Facing, rtl, 2, 3), 4..5);
            assert_eq!(range(4, ViewMode::FacingFirstSingle, rtl, 2, 3), 3..4);
            assert_eq!(range(5, ViewMode::FacingFirstSingle, rtl, 0, 1), 0..1);
            assert_eq!(range(5, ViewMode::FacingFirstSingle, rtl, 0, 2), 0..3);
            assert_eq!(range(5, ViewMode::FacingFirstSingle, rtl, 1, 3), 1..5);
            assert_eq!(range(6, ViewMode::FacingFirstSingle, rtl, 2, 4), 3..6);
        }

        let legacy = json!("facing-first-single landscape");
        assert_eq!(
            group_payload(&legacy, ViewMode::FacingFirstSingle, 0),
            legacy
        );
        assert_eq!(
            group_payload(&legacy, ViewMode::FacingFirstSingle, 1),
            json!("facing landscape")
        );
        let plan = json!({"choice":"all","viewMode":"facing-first-single","direction":"rtl"});
        assert_eq!(group_payload(&plan, ViewMode::FacingFirstSingle, 0), plan);
        assert_eq!(
            group_payload(&plan, ViewMode::FacingFirstSingle, 2)["viewMode"],
            json!("facing")
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn grouped_composition_matches_single_pass() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let write_fixture = |name: &str, bad_annot_page: Option<u32>| {
            fn push_obj(bytes: &mut Vec<u8>, offsets: &mut Vec<usize>, body: String) -> usize {
                offsets.push(bytes.len());
                let id = offsets.len() - 1;
                bytes.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
                id
            }
            let mut bytes = b"%PDF-1.7\n".to_vec();
            let mut offsets = vec![0usize];
            push_obj(
                &mut bytes,
                &mut offsets,
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
            );
            let mut page_ids = Vec::new();
            let pages_slot = offsets.len();
            offsets.push(0);
            for index in 0..5u32 {
                let width = 200 + index * 20;
                let content_id = push_obj(&mut bytes, &mut offsets, {
                    let stream = format!("{} 40 40 80 re f", 20 + index * 25);
                    format!(
                        "<< /Length {} >>\nstream\n{stream}\nendstream",
                        stream.len()
                    )
                });
                let ap_id = push_obj(&mut bytes, &mut offsets, {
                    let stream = "1 0 0 rg 0 0 60 18 re f";
                    format!(
                        "<< /Type /XObject /Subtype /Form /BBox [0 0 60 18] /Length {} >>\nstream\n{stream}\nendstream",
                        stream.len()
                    )
                });
                let mut annots = vec![push_obj(
                    &mut bytes,
                    &mut offsets,
                    format!(
                        "<< /Type /Annot /Subtype /FreeText /Rect [10 {} 70 {}] /F 4 /AP << /N {ap_id} 0 R >> >>",
                        180 + index * 15,
                        198 + index * 15,
                    ),
                )];
                if bad_annot_page == Some(index + 1) {
                    annots.push(push_obj(
                        &mut bytes,
                        &mut offsets,
                        "<< /Type /Annot /Subtype /Stamp /Rect [10 10 40 40] /F 4 >>".into(),
                    ));
                }
                let annot_refs: Vec<String> =
                    annots.into_iter().map(|id| format!("{id} 0 R")).collect();
                let page_id = push_obj(
                    &mut bytes,
                    &mut offsets,
                    format!(
                        "<< /Type /Page /Parent {pages_slot} 0 R /MediaBox [0 0 {width} 300] /Contents {content_id} 0 R /Annots [{}] >>",
                        annot_refs.join(" ")
                    ),
                );
                page_ids.push(page_id);
            }
            let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
            offsets[pages_slot] = bytes.len();
            bytes.extend_from_slice(
                format!(
                    "{pages_slot} 0 obj\n<< /Type /Pages /Kids [{}] /Count 5 >>\nendobj\n",
                    kids.join(" ")
                )
                .as_bytes(),
            );
            let xref = bytes.len();
            bytes.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
            );
            for offset in &offsets[1..] {
                bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
            }
            bytes.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                    offsets.len()
                )
                .as_bytes(),
            );
            let path = root.join(name);
            fs::write(&path, bytes).unwrap();
            path
        };
        let path = write_fixture("five-marks.pdf", None);
        let bad_path = write_fixture("five-omitted.pdf", Some(4));

        let stop = Stop::default();
        let assert_identical = |single: &Prepared, grouped: &Prepared, expected_sheets: u32| {
            assert_eq!(single.sheets, expected_sheets);
            assert_eq!(grouped.sheets, expected_sheets);
            assert_eq!(single.layout, grouped.layout);
            assert_eq!(single.omitted, grouped.omitted);
            assert_eq!(single.warnings, grouped.warnings);
            let single_sizes = engine::read_page_sizes(single.pdf.path()).unwrap();
            let grouped_sizes = engine::read_page_sizes(grouped.pdf.path()).unwrap();
            assert_eq!(single_sizes.page_count, expected_sheets);
            assert_eq!(grouped_sizes.page_count, expected_sheets);
            for sheet in 1..=expected_sheets {
                let s = &single_sizes.pages[sheet as usize - 1];
                let g = &grouped_sizes.pages[sheet as usize - 1];
                assert!((s.width_points - g.width_points).abs() < 0.01);
                assert!((s.height_points - g.height_points).abs() < 0.01);
                let s_img = crate::pilot_edit::optimize::render_preview(
                    single.pdf.path(),
                    sheet,
                    s,
                    &|| false,
                )
                .unwrap();
                let g_img = crate::pilot_edit::optimize::render_preview(
                    grouped.pdf.path(),
                    sheet,
                    g,
                    &|| false,
                )
                .unwrap();
                assert_eq!(s_img.image, g_img.image);
            }
        };

        // Print semantics (legacy payloads): Facing, FacingFirstSingle, Single+Portrait.
        for (pages, mode, payload, expected_sheets) in [
            (
                vec![1, 2, 3, 4, 5],
                ViewMode::Facing,
                json!("facing auto"),
                3u32,
            ),
            (
                vec![1, 2, 3, 4, 5],
                ViewMode::FacingFirstSingle,
                json!("facing-first-single auto"),
                3u32,
            ),
            (
                vec![1, 2, 3],
                ViewMode::Single,
                json!("single portrait"),
                3u32,
            ),
        ] {
            let mut source = super::super::tests::local_source(&root, path.clone());
            source.total = 5;
            let export = Export {
                format: Format::Pdf,
                pages,
                conversion: Conversion::Original,
                bookmarks: false,
            };
            let (source, snapshot) = source.layout_input(&stop).unwrap();
            let (single, _) = export
                .compose_pdf(
                    &source,
                    snapshot.clone(),
                    Default::default(),
                    mode,
                    payload.clone(),
                    u64::MAX,
                    &stop,
                    &mut |_, _| {},
                )
                .unwrap();
            let (grouped, _) = export
                .compose_pdf(
                    &source,
                    snapshot,
                    Default::default(),
                    mode,
                    payload,
                    1,
                    &stop,
                    &mut |_, _| {},
                )
                .unwrap();
            assert_identical(&single, &grouped, expected_sheets);
        }

        // Layout export semantics: marks on Single, RTL Facing (odd), RTL FacingFirstSingle
        // (even 4-page odd tail & 5-page), and TTB A4 subset.
        for (pages, layout, expected_sheets) in [
            (
                vec![1, 2, 3, 4, 5],
                PdfLayout {
                    marks: true,
                    ..Default::default()
                },
                5u32,
            ),
            (
                vec![1, 2, 3, 4, 5],
                PdfLayout {
                    print: Print {
                        layout: ViewMode::Facing,
                        ..Default::default()
                    },
                    direction: Direction::Rtl,
                    marks: true,
                    ..Default::default()
                },
                3u32,
            ),
            (
                vec![1, 2, 3, 4],
                PdfLayout {
                    print: Print {
                        layout: ViewMode::FacingFirstSingle,
                        ..Default::default()
                    },
                    direction: Direction::Rtl,
                    ..Default::default()
                },
                3u32,
            ),
            (
                vec![1, 2, 3, 4, 5],
                PdfLayout {
                    print: Print {
                        layout: ViewMode::FacingFirstSingle,
                        ..Default::default()
                    },
                    direction: Direction::Rtl,
                    ..Default::default()
                },
                3u32,
            ),
            (
                vec![1, 3, 4, 5],
                PdfLayout {
                    print: Print {
                        layout: ViewMode::Facing,
                        ..Default::default()
                    },
                    direction: Direction::Ttb,
                    paper: Paper::A4,
                    ..Default::default()
                },
                2u32,
            ),
        ] {
            let mut source = super::super::tests::local_source(&root, path.clone());
            source.total = 5;
            let export = Export {
                format: Format::Pdf,
                pages,
                conversion: Conversion::Original,
                bookmarks: false,
            };
            let (source, snapshot) = source.layout_input(&stop).unwrap();
            let (single, _) = export
                .compose_layout_with_budget(
                    snapshot.clone(),
                    layout,
                    &source,
                    u64::MAX,
                    &stop,
                    &mut |_, _| {},
                )
                .unwrap();
            let (grouped, _) = export
                .compose_layout_with_budget(snapshot, layout, &source, 1, &stop, &mut |_, _| {})
                .unwrap();
            assert_identical(&single, &grouped, expected_sheets);
        }

        // Omitted annotation on page 4: Print keeps remapped warning, Layout Export fails identically.
        let export_layout = PdfLayout {
            print: Print {
                layout: ViewMode::Facing,
                ..Default::default()
            },
            marks: true,
            ..Default::default()
        };
        for (pages, expected_sheets) in [(vec![1, 2, 3, 4, 5], 3u32), (vec![1, 3, 4, 5], 2u32)] {
            let mut bad_source = super::super::tests::local_source(&root, bad_path.clone());
            bad_source.total = 5;
            let bad_export = Export {
                format: Format::Pdf,
                pages,
                conversion: Conversion::Original,
                bookmarks: false,
            };
            let (bad_source, bad_snapshot) = bad_source.layout_input(&stop).unwrap();
            let (single_print, _) = bad_export
                .compose_pdf(
                    &bad_source,
                    bad_snapshot.clone(),
                    Default::default(),
                    ViewMode::Facing,
                    json!("facing auto"),
                    u64::MAX,
                    &stop,
                    &mut |_, _| {},
                )
                .unwrap();
            let (grouped_print, _) = bad_export
                .compose_pdf(
                    &bad_source,
                    bad_snapshot.clone(),
                    Default::default(),
                    ViewMode::Facing,
                    json!("facing auto"),
                    1,
                    &stop,
                    &mut |_, _| {},
                )
                .unwrap();
            assert_eq!(single_print.omitted, 1);
            assert_eq!(single_print.warnings[0].page, 4);
            assert_identical(&single_print, &grouped_print, expected_sheets);
            let single_err = bad_export
                .compose_layout_with_budget(
                    bad_snapshot.clone(),
                    export_layout,
                    &bad_source,
                    u64::MAX,
                    &stop,
                    &mut |_, _| {},
                )
                .err()
                .expect("single-pass layout export should fail on omitted annotation");
            let grouped_err = bad_export
                .compose_layout_with_budget(
                    bad_snapshot,
                    export_layout,
                    &bad_source,
                    1,
                    &stop,
                    &mut |_, _| {},
                )
                .err()
                .expect("grouped layout export should fail on omitted annotation");
            assert_eq!(single_err.code, "omitted");
            assert_eq!(single_err.message, "4");
            assert_eq!(grouped_err.code, single_err.code);
            assert_eq!(grouped_err.message, single_err.message);
        }
        crate::jobs::cleanup_done();
    }
}
