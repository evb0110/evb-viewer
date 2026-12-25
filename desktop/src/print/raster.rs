//! Windows GDI consumes one prepared sheet at a time. A few sheets share one
//! engine job, which draws them side by side. The engine's page and pixel
//! limits stay local to that group, even for a long print job.
use crate::{
    engine::{Error, JobBudget, Outcome, Scratch},
    jobs::Stop,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs::File, io::Read, ops::RangeInclusive};

/// The engine draws no more pages than this at once.
const MAX_GROUP: u64 = 8;

/// The sheets one engine job draws side by side: as many as the engine gets
/// workers for from this budget, so little memory means a small group.
fn group_size(budget: JobBudget) -> u32 {
    (budget.memory_mb.saturating_sub(256) / 384)
        .min(budget.cores as u64)
        .clamp(1, MAX_GROUP) as u32
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raster {
    files: Vec<Part>,
    page_sizes: Vec<PageSize>,
}

#[derive(Deserialize)]
struct Part {
    offset: u64,
    length: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PageSize {
    pub(super) width_pts: f64,
    pub(super) height_pts: f64,
}

/// What the printer reports of its paper, in device pixels.
pub(super) struct Paper {
    pub(super) dpi: (f64, f64),
    pub(super) size: (f64, f64),
    pub(super) printable: (f64, f64),
    /// Where the printable area starts on the paper. Drawing starts there.
    pub(super) offset: (f64, f64),
}

/// Where a page goes in the printable area, in device pixels.
#[derive(Debug, PartialEq)]
pub(super) struct Place {
    /// The page is turned a quarter to the left, so its top is at the left edge.
    pub(super) turned: bool,
    pub(super) origin: (f64, f64),
    pub(super) size: (f64, f64),
}

/// Shrinks a page that is too large, never enlarges one, and turns it where that prints it larger:
/// a landscape page on portrait paper. It stands in the middle of the paper, not of the printable
/// area, whose margins can differ from side to side.
pub(super) fn place(page: &PageSize, paper: &Paper) -> Place {
    let fit = |width_pts: f64, height_pts: f64| {
        let natural_w = width_pts / 72.0 * paper.dpi.0;
        let natural_h = height_pts / 72.0 * paper.dpi.1;
        let scale = (paper.printable.0 / natural_w)
            .min(paper.printable.1 / natural_h)
            .min(1.0);
        (scale, (natural_w * scale, natural_h * scale))
    };
    let (upright, size) = fit(page.width_pts, page.height_pts);
    let (sideways, turned_size) = fit(page.height_pts, page.width_pts);
    // A gain of less than one percent is rounding, not a reason to turn a page.
    let turned = sideways > upright * 1.01;
    let size = if turned { turned_size } else { size };
    let middle = |paper: f64, offset: f64, printable: f64, size: f64| {
        ((paper - size) / 2.0 - offset)
            .min(printable - size)
            .max(0.0)
    };
    Place {
        turned,
        origin: (
            middle(paper.size.0, paper.offset.0, paper.printable.0, size.0),
            middle(paper.size.1, paper.offset.1, paper.printable.1, size.1),
        ),
        size,
    }
}

/// Turns a page a quarter to the left.
pub(super) fn turn(page: image::RgbaImage) -> image::RgbaImage {
    image::imageops::rotate270(&page)
}

pub(super) fn check(stop: &Stop) -> Result<(), Error> {
    if stop.stopped() {
        return Err(Error::new("cancelled", "the print job was cancelled"));
    }
    Ok(())
}

/// Draws every sheet in order, a group of them in one engine job. A group of
/// heavy sheets can take long, so `run` gets the question whether the print was
/// cancelled and must end the job at once when it was.
pub(super) fn draw(
    sheets: u32,
    budget: JobBudget,
    stop: &Stop,
    mut run: impl FnMut(&Scratch, Value, &dyn Fn() -> bool) -> Result<Outcome, Error>,
    mut page: impl FnMut(&[u8], &PageSize) -> Result<(), Error>,
) -> Result<(), Error> {
    let step = group_size(budget);
    let mut first = 1;
    while first <= sheets {
        let last = sheets.min(first.saturating_add(step - 1));
        match rasterize(first..=last, stop, &mut run) {
            Ok(group) => group.draw(stop, &mut page)?,
            // Together they pass the engine's limit, which each keeps alone.
            Err(error) if error.code == "too-large" && first < last => {
                for number in first..=last {
                    rasterize(number..=number, stop, &mut run)?.draw(stop, &mut page)?;
                }
            }
            Err(error) => return Err(error),
        }
        first = last + 1;
    }
    check(stop)
}

/// The drawn sheets of one engine job, in the order of the document.
struct Group {
    // Closed before the scratch below removes it.
    file: File,
    sheets: Vec<(u64, PageSize)>,
    // Each engine job owns its own output and checkpoints. Both go before the
    // next group starts, leaving the prepared PDF alone.
    _scratch: Scratch,
}

fn rasterize(
    numbers: RangeInclusive<u32>,
    stop: &Stop,
    run: &mut impl FnMut(&Scratch, Value, &dyn Fn() -> bool) -> Result<Outcome, Error>,
) -> Result<Group, Error> {
    check(stop)?;
    let numbers: Vec<u32> = numbers.collect();
    let scratch = Scratch::create()?;
    let outcome = run(
        &scratch,
        json!({
            "kind": "image-export",
            "options": {
                "source": "pdf", "format": "png", "desktop": true,
                "print": true, "pageNumbers": numbers,
            },
        }),
        &|| stop.stopped(),
    )?;
    let stream = outcome
        .output
        .ok_or_else(|| Error::new("protocol", "the print raster has no output"))?;
    let Raster { files, page_sizes } =
        serde_json::from_value(outcome.report).map_err(|error| Error::new("protocol", error))?;
    let file = File::open(stream)?;
    let mut end = Some(0u64);
    for part in &files {
        end = end
            .filter(|&end| part.offset == end && part.length > 0)
            .and_then(|end| end.checked_add(part.length));
    }
    if files.len() != numbers.len()
        || page_sizes.len() != numbers.len()
        || end != Some(file.metadata()?.len())
        || page_sizes
            .iter()
            .flat_map(|size| [size.width_pts, size.height_pts])
            .any(|side| !side.is_finite() || side <= 0.)
    {
        return Err(Error::new("protocol", "print raster report disagrees"));
    }
    Ok(Group {
        file,
        sheets: files
            .into_iter()
            .map(|part| part.length)
            .zip(page_sizes)
            .collect(),
        _scratch: scratch,
    })
}

impl Group {
    fn draw(
        mut self,
        stop: &Stop,
        page: &mut impl FnMut(&[u8], &PageSize) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for (length, size) in &self.sheets {
            check(stop)?;
            let mut png = vec![0; *length as usize];
            self.file.read_exact(&mut png)?;
            page(&png, size)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A4 at 600 dpi with the margins of a common laser printer: 100 pixels at the left, the right
    /// and the top, 300 at the bottom.
    fn a4() -> Paper {
        Paper {
            dpi: (600., 600.),
            size: (4960., 7016.),
            printable: (4760., 6616.),
            offset: (100., 100.),
        }
    }

    fn page(width_pts: f64, height_pts: f64) -> PageSize {
        PageSize {
            width_pts,
            height_pts,
        }
    }

    #[test]
    fn a_landscape_page_fills_portrait_paper() {
        let upright = place(&page(595.28, 841.89), &a4());
        let turned = place(&page(841.89, 595.28), &a4());
        assert!(!upright.turned);
        assert!(
            (turned.size.0 - upright.size.0).abs() < 1.
                && (turned.size.1 - upright.size.1).abs() < 1.,
            "a landscape page is printed at {:?}, an upright one at {:?}",
            turned.size,
            upright.size
        );
        assert!(turned.turned);
        // The same the other way round: an upright page on paper set to landscape.
        let landscape = Paper {
            dpi: (600., 600.),
            size: (7016., 4960.),
            printable: (6616., 4760.),
            offset: (100., 100.),
        };
        assert!(place(&page(595.28, 841.89), &landscape).turned);
        assert!(!place(&page(841.89, 595.28), &landscape).turned);
    }

    #[test]
    fn a_page_that_gains_nothing_is_not_turned() {
        // A square page, and a small landscape one that fits as it is.
        for (width, height) in [(900., 900.), (300., 200.)] {
            assert!(!place(&page(width, height), &a4()).turned);
        }
        let small = place(&page(300., 200.), &a4());
        assert_eq!(small.size.0.round(), 2500., "natural size");
    }

    #[test]
    fn a_page_is_centred_on_the_paper_and_stays_where_the_printer_prints() {
        let paper = a4();
        let small = place(&page(300., 200.), &paper);
        let top = paper.offset.1 + small.origin.1;
        let bottom = paper.size.1 - top - small.size.1;
        assert!((top - bottom).abs() < 1., "{top} above, {bottom} below");
        for (width, height) in [(595.28, 841.89), (841.89, 595.28), (2384., 3370.)] {
            let Place { origin, size, .. } = place(&page(width, height), &paper);
            assert!(origin.0 >= 0. && origin.0 + size.0 <= paper.printable.0 + 1e-6);
            assert!(origin.1 >= 0. && origin.1 + size.1 <= paper.printable.1 + 1e-6);
        }
    }

    #[test]
    fn a_turned_page_has_its_top_at_the_left_edge() {
        // One row: the left pixel, then the right one.
        let row = image::RgbaImage::from_raw(2, 1, vec![1, 1, 1, 255, 2, 2, 2, 255]).unwrap();
        let column = turn(row);
        assert_eq!(column.dimensions(), (1, 2));
        assert_eq!(
            column.get_pixel(0, 1).0[0],
            1,
            "the left side is at the foot"
        );
    }

    // Echo each requested sheet number as its content marker. Like the engine,
    // refuse a job whose sheets pass the print budget together.
    fn sheet(scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        assert_eq!(job["kind"], "image-export");
        let options = &job["options"];
        assert_eq!(options["print"], true);
        assert_eq!(options["format"], "png");
        let numbers: Vec<u32> = serde_json::from_value(options["pageNumbers"].clone()).unwrap();
        if numbers.len() > 20 {
            return Err(Error::new("too-large", "too many sheets"));
        }
        let path = scratch.path().join("output");
        fs::write(
            &path,
            numbers
                .iter()
                .flat_map(|number| number.to_be_bytes())
                .collect::<Vec<_>>(),
        )?;
        let report = json!({
            "files": (0..numbers.len()).map(|i| json!({"offset": 4 * i, "length": 4})).collect::<Vec<_>>(),
            "pageSizes": vec![json!({"widthPts":595.28,"heightPts":841.89}); numbers.len()],
        });
        Ok(Outcome {
            output: Some(path),
            report,
        })
    }

    fn budget(cores: usize, memory_mb: u64) -> JobBudget {
        JobBudget { cores, memory_mb }
    }

    fn numbers(job: &Value) -> Vec<u32> {
        serde_json::from_value(job["options"]["pageNumbers"].clone()).unwrap()
    }

    #[test]
    fn long_books_print_in_sheet_order_and_share_engine_jobs() {
        for (count, cores, memory_mb, jobs) in [
            (21, 1, 4096, 21),
            (21, 4, 4096, 6),
            (150, 64, 4096, 19),
            // Little memory makes the groups smaller, whatever the cores.
            (21, 8, 1024, 11),
            (21, 8, 512, 21),
        ] {
            let (mut pages, mut started) = (Vec::new(), 0);
            draw(
                count,
                budget(cores, memory_mb),
                &Stop::default(),
                |scratch, job, _| {
                    started += 1;
                    sheet(scratch, job)
                },
                |png, size| {
                    assert_eq!((size.width_pts, size.height_pts), (595.28, 841.89));
                    pages.push(u32::from_be_bytes(png.try_into().unwrap()));
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(pages, (1..=count).collect::<Vec<_>>());
            assert_eq!(started, jobs);
        }
    }

    #[test]
    fn sheets_too_large_together_print_one_by_one() {
        let mut pages = Vec::new();
        draw(
            6,
            budget(4, 4096),
            &Stop::default(),
            |scratch, job, _| {
                let numbers = numbers(&job);
                if numbers.len() > 1 && numbers.contains(&3) {
                    return Err(Error::new("too-large", "too many pixels"));
                }
                sheet(scratch, job)
            },
            |png, _| {
                pages.push(u32::from_be_bytes(png.try_into().unwrap()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(pages, [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn a_later_render_failure_stops_the_document() {
        let mut drawn = 0;
        let result = draw(
            21,
            budget(2, 4096),
            &Stop::default(),
            |scratch, job, _| {
                if numbers(&job).contains(&4) {
                    return Err(Error::new("too-large", "oversized sheet"));
                }
                sheet(scratch, job)
            },
            |_, _| {
                drawn += 1;
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().message, "oversized sheet");
        assert_eq!(drawn, 3);
    }

    #[test]
    fn cancelling_between_sheets_stops_before_the_next_one() {
        let stop = Stop::default();
        let (mut rendered, mut drawn) = (0, 0);
        let result = draw(
            21,
            budget(4, 4096),
            &stop,
            |scratch, job, _| {
                rendered += 1;
                sheet(scratch, job)
            },
            |_, _| {
                drawn += 1;
                stop.stop();
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!((rendered, drawn), (1, 1));
    }

    #[test]
    fn cancelling_ends_the_running_job_and_starts_no_other() {
        let stop = Stop::default();
        let mut started = 0;
        let result = draw(
            21,
            budget(4, 4096),
            &stop,
            |_, _, stopped| {
                started += 1;
                assert!(!stopped());
                stop.stop();
                assert!(stopped(), "the running job is not told of the cancel");
                Err(Error::new("cancelled", "the engine was stopped"))
            },
            |_, _| panic!("drew a sheet of a cancelled print"),
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!(started, 1);
    }

    #[test]
    fn cancelling_before_sheets_print_one_by_one_starts_none_of_them() {
        let stop = Stop::default();
        let mut started = 0;
        let result = draw(
            8,
            budget(8, 4096),
            &stop,
            |_, _, _| {
                started += 1;
                stop.stop();
                Err(Error::new("too-large", "too many pixels"))
            },
            |_, _| panic!("drew a sheet of a cancelled print"),
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!(started, 1);
    }

    #[test]
    fn cancelling_during_the_last_sheet_cancels_the_document() {
        let stop = Stop::default();
        let result = draw(
            1,
            budget(1, 4096),
            &stop,
            |scratch, job, _| sheet(scratch, job),
            |_, _| {
                stop.stop();
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
    }

    #[test]
    fn a_malformed_sheet_is_never_drawn() {
        for (key, value) in [
            ("files", json!([{"offset":1,"length":3}])),
            ("files", json!([{"offset":0,"length":3}])),
            (
                "files",
                json!([{"offset":0,"length":2},{"offset":2,"length":2}]),
            ),
            ("pageSizes", json!([])),
            ("pageSizes", json!([{"widthPts":0,"heightPts":1}])),
        ] {
            let result = draw(
                1,
                budget(1, 4096),
                &Stop::default(),
                |scratch, job, _| {
                    let mut output = sheet(scratch, job)?;
                    output.report[key] = value.clone();
                    Ok(output)
                },
                |_, _| panic!("drew a malformed sheet"),
            );
            assert_eq!(result.unwrap_err().code, "protocol");
        }
    }
}
