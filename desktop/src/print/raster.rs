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

pub(super) fn check(stop: &Stop) -> Result<(), Error> {
    if stop.stopped() {
        return Err(Error::new("cancelled", "the print job was cancelled"));
    }
    Ok(())
}

/// Draws every sheet in order, a group of them in one engine job: a group then
/// takes about as long as one sheet, so a cancelled print still stops soon.
pub(super) fn draw(
    sheets: u32,
    budget: JobBudget,
    stop: &Stop,
    mut run: impl FnMut(&Scratch, Value) -> Result<Outcome, Error>,
    mut page: impl FnMut(&[u8], &PageSize) -> Result<(), Error>,
) -> Result<(), Error> {
    check(stop)?;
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
    Ok(())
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
    run: &mut impl FnMut(&Scratch, Value) -> Result<Outcome, Error>,
) -> Result<Group, Error> {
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
    )?;
    check(stop)?;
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
            let mut png = vec![0; *length as usize];
            self.file.read_exact(&mut png)?;
            page(&png, size)?;
            check(stop)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
                |scratch, job| {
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
            |scratch, job| {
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
            |scratch, job| {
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
            |scratch, job| {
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
                |scratch, job| {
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
