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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

impl Orientation {
    pub(crate) fn wire_name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scaling {
    /// Shrink oversized pages to fit the paper; never enlarge small pages.
    #[default]
    ShrinkToFit,
    /// Scale pages up or down to fit the paper.
    Fit,
    /// Print at 1:1 physical size (100%).
    ActualSize,
}

impl Scaling {
    pub(crate) fn wire_name(self) -> &'static str {
        match self {
            Self::ShrinkToFit => "shrink-to-fit",
            Self::Fit => "fit",
            Self::ActualSize => "actual-size",
        }
    }
}

/// Physical paper dimensions and hardware margins in PDF points (1/72 inch).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintPaper {
    pub width: f64,
    pub height: f64,
    pub margin_left: f64,
    pub margin_right: f64,
    pub margin_top: f64,
    pub margin_bottom: f64,
}

impl PrintPaper {
    #[cfg(any(not(any(target_os = "macos", windows)), test))]
    pub const fn a4() -> Self {
        Self {
            width: 595.28,
            height: 841.89,
            margin_left: 0.0,
            margin_right: 0.0,
            margin_top: 0.0,
            margin_bottom: 0.0,
        }
    }

    fn wire_json(self) -> Value {
        json!({
            "width": self.width,
            "height": self.height,
            "marginLeft": self.margin_left,
            "marginRight": self.margin_right,
            "marginTop": self.margin_top,
            "marginBottom": self.margin_bottom,
        })
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PrintTarget {
    /// Keep each page or 2-up spread at its natural size so the system print
    /// dialog chooses paper and scaling.
    Natural,
    /// Lay out onto a fixed sheet size, orienting the sheet MediaBox to match.
    FixedSheet(PrintPaper),
    /// Lay out onto a printer's fixed-orientation physical paper (Windows GDI).
    FixedFeed(PrintPaper),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Print {
    pub layout: ViewMode,
    pub orientation: Orientation,
    pub scaling: Scaling,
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
    pdf: Pdf,
    title: PathBuf,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    orientation: Orientation,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    scaling: Scaling,
    pub sheets: u32,
    pub omitted: u32,
    pub warnings: Vec<Warning>,
}

impl Prepared {
    #[cfg(test)]
    pub(crate) fn for_test(omitted: u32, warnings: Vec<Warning>) -> Self {
        Self {
            pdf: Pdf::Test(PathBuf::from("test.pdf")),
            title: PathBuf::from("test.pdf"),
            orientation: Orientation::Auto,
            scaling: Scaling::ShrinkToFit,
            sheets: 1,
            omitted,
            warnings,
        }
    }

    #[cfg(windows)]
    pub fn spool(self, printer: print::WindowsPrinter, stop: Stop) -> Result<Value, Error> {
        #[cfg(test)]
        if matches!(self.pdf, Pdf::Test(_)) {
            let _ = (printer, stop);
            return Ok(json!({
                "route": "test",
                "confirmed": true,
            }));
        }
        let title = self
            .title
            .file_name()
            .map_or_else(|| "document.pdf".into(), |name| name.to_string_lossy());
        printer.spool(self.pdf.path(), &title, Some(self.sheets), None, &stop)
    }

    pub fn deliver(
        self,
        printer: Option<String>,
        #[cfg(windows)] stop: Stop,
        #[cfg(any(target_os = "linux", windows))] parent: print::DialogParent,
    ) -> Result<Value, Error> {
        #[cfg(test)]
        if matches!(self.pdf, Pdf::Test(_)) {
            #[cfg(any(target_os = "linux", windows))]
            let _ = parent;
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
            #[cfg(target_os = "macos")]
            self.orientation,
            #[cfg(target_os = "macos")]
            self.scaling,
            #[cfg(windows)]
            self.sheets,
            #[cfg(windows)]
            stop,
            #[cfg(any(target_os = "linux", windows))]
            parent,
        )
    }
}

impl Print {
    pub fn validate_pages(pages: &[u32], total: u32) -> Result<(), Error> {
        if !valid_pages(pages, total) {
            return Err(Error::new("pages", "Invalid print selection"));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    pub fn default_target(self) -> PrintTarget {
        #[cfg(target_os = "macos")]
        {
            PrintTarget::Natural
        }
        #[cfg(not(target_os = "macos"))]
        {
            if self.layout == ViewMode::Single
                && self.orientation == Orientation::Auto
                && self.scaling == Scaling::ShrinkToFit
            {
                PrintTarget::Natural
            } else {
                PrintTarget::FixedSheet(PrintPaper::a4())
            }
        }
    }

    pub(crate) fn payload_for(self, target: PrintTarget) -> Value {
        let layout = match self.layout {
            ViewMode::Single => "single",
            ViewMode::Facing => "facing",
            ViewMode::FacingFirstSingle => "facing-first-single",
        };
        let target = match target {
            PrintTarget::Natural => json!({ "kind": "natural" }),
            PrintTarget::FixedSheet(paper) => {
                json!({ "kind": "fixed-sheet", "paper": paper.wire_json() })
            }
            PrintTarget::FixedFeed(paper) => {
                json!({ "kind": "fixed-feed", "paper": paper.wire_json() })
            }
        };
        json!({
            "viewMode": layout,
            "orientation": self.orientation.wire_name(),
            "scaling": self.scaling.wire_name(),
            "target": target,
        })
    }

    pub(crate) fn allows_unchanged_source(self, target: PrintTarget) -> bool {
        self.layout == ViewMode::Single && matches!(target, PrintTarget::Natural)
    }

    pub fn sheets(self, pages: u32) -> u32 {
        match self.layout {
            ViewMode::Single => pages,
            ViewMode::Facing => pages.div_ceil(2),
            ViewMode::FacingFirstSingle => 1 + pages / 2,
        }
    }

    #[cfg(not(windows))]
    pub fn prepare(
        self,
        source: &Source,
        pages: Vec<u32>,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<Prepared, Error> {
        self.prepare_for_target(source, pages, self.default_target(), stop, progress)
    }

    pub fn prepare_for_target(
        self,
        source: &Source,
        pages: Vec<u32>,
        target: PrintTarget,
        stop: &Stop,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<Prepared, Error> {
        Self::validate_pages(&pages, source.total)?;
        let selected_pages = pages.clone();
        let count = pages.len() as u32;
        let snapshot = source.snapshot(stop)?;
        let pdf = if source.components.is_some() {
            let export = Export {
                format: Format::Pdf,
                pages,
                conversion: Conversion::Original,
                bookmarks: false,
            };
            let job = export.job(Format::Pdf, true, &snapshot.components);
            let (output, report) = run_job(source.owner, snapshot.inputs, job, stop, progress)?;
            if report["pageCount"] != count {
                return Err(Error::new("pages", "Incomplete DjVu print selection"));
            }
            Pdf::Generated(output)
        } else if count != source.total {
            let job = json!({"kind":"pdf-operation","options":{"operation":"extractPages","pages":pages}});
            let (output, report) = run_job(source.owner, snapshot.inputs, job, stop, progress)?;
            if report["pageCount"] != count {
                return Err(Error::new("pages", "Incomplete PDF print selection"));
            }
            Pdf::Generated(output)
        } else {
            Pdf::Original(snapshot)
        };
        let sheets = self.sheets(count);
        let job = json!({
            "kind": "pdf-operation",
            "options": {
                "operation": "printLayoutFile",
                "payload": self.payload_for(target),
            },
        });
        let (output, report) = process(
            source.owner,
            vec![pdf.path().to_owned()],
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
        let warnings = remap_warnings(&report["data"], &selected_pages);
        if report["pageCount"] != sheets {
            return Err(invalid());
        }
        let pdf = match output {
            Some(file) if report["bytes"] == fs::metadata(&file.path)?.len() => {
                Pdf::Generated(file)
            }
            None if self.allows_unchanged_source(target) && report["bytes"] == 0 => pdf,
            _ => return Err(invalid()),
        };
        let sizes = engine::read_page_sizes(pdf.path())?;
        if sizes.page_count != sheets
            || sizes.pages.len() != sheets as usize
            || sizes.pages.iter().enumerate().any(|(i, p)| {
                p.page_number != i as u32 + 1
                    || ![p.width_points, p.height_points, p.user_unit]
                        .iter()
                        .all(|v| v.is_finite() && *v > 0.)
            })
        {
            return Err(invalid());
        }
        snapshot::check(stop)?;
        progress(count, count);
        Ok(Prepared {
            pdf,
            title: source.destination.clone(),
            orientation: self.orientation,
            scaling: self.scaling,
            sheets,
            omitted,
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_selected_physical_page_has_one_slot_in_the_expected_spreads() {
        for (layout, counts) in [
            (ViewMode::Single, [1, 2, 3, 4, 5, 6]),
            (ViewMode::Facing, [1, 1, 2, 2, 3, 3]),
            (ViewMode::FacingFirstSingle, [1, 2, 2, 3, 3, 4]),
        ] {
            let print = Print {
                layout,
                ..Print::default()
            };
            for (i, expected) in counts.into_iter().enumerate() {
                assert_eq!(print.sheets(i as u32 + 1), expected);
            }
        }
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
    fn print_payload_carries_scaling_and_target_and_allows_single_natural_fast_path() {
        let default = Print::default();
        assert_eq!(default.scaling, Scaling::ShrinkToFit);
        assert!(default.allows_unchanged_source(PrintTarget::Natural));
        assert!(
            Print {
                layout: ViewMode::Single,
                orientation: Orientation::Landscape,
                scaling: Scaling::ActualSize,
            }
            .allows_unchanged_source(PrintTarget::Natural)
        );
        assert!(
            !Print {
                layout: ViewMode::Facing,
                orientation: Orientation::Auto,
                scaling: Scaling::ShrinkToFit,
            }
            .allows_unchanged_source(PrintTarget::Natural)
        );
        assert!(!default.allows_unchanged_source(PrintTarget::FixedFeed(PrintPaper::a4())));

        #[cfg(target_os = "macos")]
        {
            assert_eq!(default.default_target(), PrintTarget::Natural);
            assert_eq!(
                Print {
                    layout: ViewMode::Facing,
                    orientation: Orientation::Landscape,
                    scaling: Scaling::ActualSize,
                }
                .default_target(),
                PrintTarget::Natural
            );
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            assert_eq!(default.default_target(), PrintTarget::Natural);
            assert_eq!(
                Print {
                    layout: ViewMode::Facing,
                    orientation: Orientation::Auto,
                    scaling: Scaling::ShrinkToFit,
                }
                .default_target(),
                PrintTarget::FixedSheet(PrintPaper::a4())
            );
            assert_eq!(
                Print {
                    layout: ViewMode::Single,
                    orientation: Orientation::Auto,
                    scaling: Scaling::ActualSize,
                }
                .default_target(),
                PrintTarget::FixedSheet(PrintPaper::a4())
            );
        }

        let paper = PrintPaper {
            width: 612.0,
            height: 792.0,
            margin_left: 18.0,
            margin_right: 18.0,
            margin_top: 18.0,
            margin_bottom: 36.0,
        };
        let payload = Print {
            layout: ViewMode::Facing,
            orientation: Orientation::Portrait,
            scaling: Scaling::ActualSize,
        }
        .payload_for(PrintTarget::FixedFeed(paper));
        assert_eq!(
            payload,
            json!({
                "viewMode": "facing",
                "orientation": "portrait",
                "scaling": "actual-size",
                "target": {
                    "kind": "fixed-feed",
                    "paper": {
                        "width": 612.0,
                        "height": 792.0,
                        "marginLeft": 18.0,
                        "marginRight": 18.0,
                        "marginTop": 18.0,
                        "marginBottom": 36.0,
                    }
                }
            })
        );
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
            let source = super::super::tests::fixture_source(&root, fixture);
            let prepare = |layout, orientation, target, pages| {
                Print {
                    layout,
                    orientation,
                    scaling: Scaling::ShrinkToFit,
                }
                .prepare_for_target(&source, pages, target, &Stop::default(), &mut |_, _| {})
                .unwrap()
            };
            let natural = prepare(
                ViewMode::Single,
                Orientation::Auto,
                PrintTarget::Natural,
                vec![1, 2],
            );
            let pair = engine::read_page_sizes(natural.pdf.path()).unwrap();
            assert_eq!(pair.page_count, 2);
            for n in [1, 2] {
                let selected = prepare(
                    ViewMode::Single,
                    Orientation::Auto,
                    PrintTarget::Natural,
                    vec![n],
                );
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
                let output = prepare(
                    layout,
                    orientation,
                    PrintTarget::FixedSheet(PrintPaper::a4()),
                    vec![1, 2],
                );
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
