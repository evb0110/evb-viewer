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
}

/// Keep the backing lease until the helper or spooler consumes the file.
enum Pdf {
    Original(snapshot::Snapshot),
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
    layout: bool,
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
            layout: false,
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
    ) -> Result<Value, Error> {
        #[cfg(test)]
        if matches!(self.pdf, Pdf::Test(_)) {
            #[cfg(any(target_os = "linux", windows))]
            let _ = (stop, parent);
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
            #[cfg(any(target_os = "linux", windows))]
            stop,
            #[cfg(any(target_os = "linux", windows))]
            parent,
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
        reach::while_it_delivers(&path, reach::patience_for(&path), move || {
            read(&self).map(|value| (self, value))
        })
        .ok_or_else(|| Error::new("timeout", "Print source stopped responding"))?
    }
}

impl Print {
    fn payload(self) -> String {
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
        let (source, pdf, _) = export.selected_pdf(source, Default::default(), stop, progress)?;
        pdf.compose(
            &source,
            &export.pages,
            self.payload().into(),
            stop,
            progress,
        )
        .map(|(prepared, _)| prepared)
    }
}

impl Export {
    /// Resolve the original ordinals once. Subsequent layout always sees local pages.
    fn selected_pdf(
        &self,
        source: Source,
        extras: super::ExtractOptions,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<(Source, Pdf, super::ConversionReport), Error> {
        if !valid_pages(&self.pages, source.total) {
            return Err(Error::new("pages", "Invalid print selection"));
        }
        let copying = stop.clone();
        let (source, snapshot) = source.read_for_print(move |s| s.snapshot(&copying))?;
        snapshot::check(stop)?;
        if source.components.is_some() {
            let job = self.job(Format::Pdf, true, &snapshot.components);
            let (output, report) = run_job(source.owner, snapshot.inputs, job, stop, progress)?;
            let notices = self.conversion_report(&report)?;
            return Ok((source, Pdf::Generated(output), notices));
        }
        let pdf = if extras.requires_extraction(self.pages.len(), source.total) {
            Pdf::Generated(source.selected(&snapshot, &self.pages, extras, stop)?.0)
        } else {
            Pdf::Original(snapshot)
        };
        Ok((source, pdf, Default::default()))
    }
}

type SheetPreview = (engine::PreviewSheet, image::RgbaImage);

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
        let preview = if let Some(sheet) = preview {
            let raster = crate::pilot_edit::optimize::render_preview(
                pdf.path(),
                1,
                &sizes.pages[0],
                &|| stop.stopped(),
            )?;
            if raster.partial {
                return Err(Error::new("preview", "Incomplete page picture"));
            }
            Some((sheet, raster.image))
        } else {
            None
        };
        snapshot::check(stop)?;
        progress(count, count);
        Ok((
            Prepared {
                layout: payload.is_object(),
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
        let (source, pdf, _) = export
            .selected_pdf(source, Default::default(), &stop, &mut |_, _| {})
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
            Pdf::Original(source.snapshot(&stop).unwrap())
                .compose(&source, &[1, 2], payload, &stop, &mut |_, _| {})
                .unwrap()
        };
        let mut plan = json!({"choice":"all","viewMode":"facing","direction":"rtl","orientation":"auto","target":"natural"});
        let (book, _) = compose(plan.clone());
        plan["renderPreview"] = true.into();
        plan["previewPage"] = 1.into();
        let (_, preview) = compose(plan);
        let (sheet, image) = preview.unwrap();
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
                }
                .prepare(source, pages, &Stop::default(), &mut |_, _| {})
                .unwrap()
            };
            let natural = prepare(ViewMode::Single, Orientation::Auto, vec![1, 2]);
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
        assert!(inputs.iter().all(|path| !path.exists()));
    }
}
