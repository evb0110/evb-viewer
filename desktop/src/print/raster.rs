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

/// The resolution to draw pages at: the printer's own. Below 300 dpi small text is soft, and above
/// 600 dpi paper shows no more, while the bitmap sent to the printer grows with the square.
pub(super) fn resolution(paper: &Paper) -> u32 {
    paper.dpi.0.max(paper.dpi.1).clamp(300., 600.) as u32
}

/// A page as Windows takes it: rows from the top, each filled up to four bytes, either one grey
/// byte for each pixel or blue, green and red.
pub(super) struct Bitmap {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) grey: bool,
    pub(super) rows: Vec<u8>,
}

/// Most pages have no colour. Sent as grey they take a quarter of what 32 bit rows take, which
/// counts in the print queue: Windows keeps the rows of every page there as they are.
pub(super) fn bitmap(png: &[u8], turned: bool) -> Result<Bitmap, Error> {
    let page = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|error| Error::new("protocol", error))?
        .into_rgb8();
    let (across, down) = page.dimensions();
    let pixels = page.as_raw().as_chunks::<3>().0;
    let grey = pixels
        .iter()
        .all(|&[red, green, blue]| red == green && green == blue);
    let (width, height) = if turned {
        (down, across)
    } else {
        (across, down)
    };
    let across = across as usize;
    let bytes = width as usize * if grey { 1 } else { 3 };
    let stride = bytes.next_multiple_of(4);
    let mut rows = vec![0; stride * height as usize];
    for (y, row) in rows.chunks_exact_mut(stride).enumerate() {
        // A turned page is read column by column, the right one first, so it needs no copy.
        let (start, step) = if turned {
            (across - 1 - y, across)
        } else {
            (y * across, 1)
        };
        let from = pixels[start..].iter().step_by(step);
        if grey {
            for (&[level, ..], to) in from.zip(&mut row[..bytes]) {
                *to = level;
            }
        } else {
            for (&[red, green, blue], to) in from.zip(row.as_chunks_mut::<3>().0) {
                *to = [blue, green, red];
            }
        }
    }
    Ok(Bitmap {
        width,
        height,
        grey,
        rows,
    })
}

/// The rows of one strip. A driver takes a page in strips more easily than at once.
const STRIP: usize = 256;

impl Bitmap {
    /// The strips with something on them. The paper is white already, so white ones stay out of
    /// the print queue.
    pub(super) fn strips(&self) -> impl Iterator<Item = (std::ops::Range<usize>, &[u8])> {
        let line = self.width as usize * if self.grey { 1 } else { 3 };
        let stride = line.next_multiple_of(4);
        self.rows
            .chunks(stride * STRIP)
            .enumerate()
            .filter(move |(_, strip)| {
                strip
                    .chunks_exact(stride)
                    .any(|row| row[..line].iter().any(|&level| level != 255))
            })
            .map(move |(index, strip)| {
                let first = index * STRIP;
                (first..first + strip.len() / stride, strip)
            })
    }
}

pub(super) fn check(stop: &Stop) -> Result<(), Error> {
    if stop.stopped() {
        return Err(Error::new("cancelled", "the print job was cancelled"));
    }
    Ok(())
}

pub(super) fn draw(
    sheets: u32,
    dpi: u32,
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
                    "print": true, "printDpi": dpi, "pageNumbers": [number],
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
    fn a_page_is_drawn_at_the_resolution_of_the_printer_within_300_and_600() {
        for (dpi, wish) in [
            ((180., 180.), 300),
            ((300., 300.), 300),
            ((600., 600.), 600),
            ((1200., 1200.), 600),
            ((360., 180.), 360),
            ((300., 600.), 600),
        ] {
            assert_eq!(resolution(&Paper { dpi, ..a4() }), wish, "{dpi:?}");
        }
    }

    fn png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
        encoded(&image::RgbImage::from_raw(width, height, rgb.to_vec()).unwrap())
    }

    fn encoded(page: &image::RgbImage) -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        page.write_to(&mut png, image::ImageFormat::Png).unwrap();
        png.into_inner()
    }

    #[test]
    fn a_page_without_colour_is_sent_as_grey_and_any_other_as_blue_green_red() {
        // Two rows of three pixels.
        let grey = png(
            3,
            2,
            &[0, 0, 0, 9, 9, 9, 255, 255, 255, 1, 1, 1, 2, 2, 2, 3, 3, 3],
        );
        let page = bitmap(&grey, false).unwrap();
        assert!(page.grey);
        assert_eq!((page.width, page.height), (3, 2));
        assert_eq!(page.rows, [0, 9, 255, 0, 1, 2, 3, 0]);
        // Turned to the left: the right column is the first row.
        let page = bitmap(&grey, true).unwrap();
        assert_eq!((page.width, page.height), (2, 3));
        assert_eq!(page.rows, [255, 3, 0, 0, 9, 2, 0, 0, 0, 1, 0, 0]);
        let page = bitmap(&png(1, 2, &[7, 7, 7, 10, 20, 30]), false).unwrap();
        assert!(!page.grey);
        assert_eq!(page.rows, [7, 7, 7, 0, 30, 20, 10, 0]);
    }

    #[test]
    fn white_strips_stay_out_of_the_print_queue() {
        let strip = STRIP as u32;
        let mut page = image::RgbImage::from_pixel(5, strip * 3 + 7, image::Rgb([255; 3]));
        assert_eq!(bitmap(&encoded(&page), false).unwrap().strips().count(), 0);
        page.put_pixel(4, strip, image::Rgb([0; 3]));
        page.put_pixel(0, strip * 3 + 6, image::Rgb([9, 0, 0]));
        let page = bitmap(&encoded(&page), false).unwrap();
        let strips: Vec<_> = page
            .strips()
            .map(|(rows, bytes)| (rows, bytes.len()))
            .collect();
        // Five pixels of three bytes, filled up to sixteen.
        assert_eq!(
            strips,
            [
                (STRIP..STRIP * 2, STRIP * 16),
                (STRIP * 3..STRIP * 3 + 7, 7 * 16)
            ]
        );
    }

    // Echo the requested sheet number as its content marker. A whole-book
    // request would exceed the engine's print budget on both fixtures.
    fn sheet(scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        assert_eq!(job["kind"], "image-export");
        let options = &job["options"];
        assert_eq!(options["print"], true);
        assert_eq!(options["format"], "png");
        assert_eq!(options["printDpi"], 600);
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
            draw(count, 600, &Stop::default(), sheet, |png, size| {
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
            600,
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
            600,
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
                600,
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
