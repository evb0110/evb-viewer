//! Windows GDI consumes one prepared sheet at a time. Keep the engine's
//! page and pixel limits local to that sheet, even for a long print job.
use crate::{
    engine::{Error, Outcome, Scratch},
    jobs::Stop,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs::File, io::Read};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raster {
    files: [Part; 1],
    page_sizes: [PageSize; 1],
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

pub(super) fn draw(
    sheets: u32,
    stop: &Stop,
    mut run: impl FnMut(&Scratch, Value) -> Result<Outcome, Error>,
    mut page: impl FnMut(&[u8], &PageSize) -> Result<(), Error>,
) -> Result<(), Error> {
    check(stop)?;
    for number in 1..=sheets {
        // Each engine job owns its own output and checkpoints. Drop both
        // before starting the next sheet, leaving the prepared PDF alone.
        let scratch = Scratch::create()?;
        let outcome = run(
            &scratch,
            json!({
                "kind": "image-export",
                "options": {
                    "source": "pdf", "format": "png", "desktop": true,
                    "print": true, "pageNumbers": [number],
                },
            }),
        )?;
        check(stop)?;
        let stream = outcome
            .output
            .ok_or_else(|| Error::new("protocol", "the print raster has no output"))?;
        let Raster {
            files: [part],
            page_sizes: [size],
        } = serde_json::from_value(outcome.report)
            .map_err(|error| Error::new("protocol", error))?;
        let mut file = File::open(stream)?;
        if part.offset != 0
            || part.length == 0
            || part.length != file.metadata()?.len()
            || ![size.width_pts, size.height_pts]
                .iter()
                .all(|v| v.is_finite() && *v > 0.)
        {
            return Err(Error::new("protocol", "print raster report disagrees"));
        }
        let mut png = vec![0; part.length as usize];
        file.read_exact(&mut png)?;
        page(&png, &size)?;
        check(stop)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    // Echo the requested sheet number as its content marker. A whole-book
    // request would exceed the engine's print budget on both fixtures.
    fn sheet(scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        assert_eq!(job["kind"], "image-export");
        let options = &job["options"];
        assert_eq!(options["print"], true);
        assert_eq!(options["format"], "png");
        let [number]: [u32; 1] = serde_json::from_value(options["pageNumbers"].clone())
            .map_err(|_| Error::new("too-large", "expected one sheet"))?;
        let path = scratch.path().join("output");
        fs::write(&path, number.to_be_bytes())?;
        Ok(Outcome {
            output: Some(path),
            report: json!({
                "files": [{"offset":0,"length":4}],
                "pageSizes": [{"widthPts":595.28,"heightPts":841.89}],
            }),
        })
    }

    #[test]
    fn long_books_print_in_sheet_order() {
        for count in [21, 150] {
            let mut pages = Vec::new();
            draw(count, &Stop::default(), sheet, |png, size| {
                assert_eq!((size.width_pts, size.height_pts), (595.28, 841.89));
                pages.push(u32::from_be_bytes(png.try_into().unwrap()));
                Ok(())
            })
            .unwrap();
            assert_eq!(pages, (1..=count).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_later_render_failure_stops_the_document() {
        let mut drawn = 0;
        let result = draw(
            21,
            &Stop::default(),
            |scratch, job| {
                if job["options"]["pageNumbers"] == json!([4]) {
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
    fn cancelling_between_sheets_stops_before_the_next_render() {
        let stop = Stop::default();
        let mut rendered = 0;
        let result = draw(
            21,
            &stop,
            |scratch, job| {
                rendered += 1;
                sheet(scratch, job)
            },
            |_, _| {
                stop.stop();
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!(rendered, 1);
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
