//! Windows GDI consumes one prepared sheet at a time. Keep the engine's
//! page and pixel limits local to that sheet, even for a long print job.
use crate::output::{Orientation, Scaling};
use crate::{
    engine::{Error, Outcome, Scratch},
    jobs::Stop,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs::File, io::Read, ops::Range};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raster {
    files: [Part; 1],
    page_sizes: [PageSize; 1],
    dpi_clamped: Option<DpiLimit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DpiLimit {
    used_dpi: u32,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reduction {
    sheets: u32,
    lowest_dpi: u32,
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
#[derive(PartialEq)]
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

impl Paper {
    pub(super) fn verify(&self, current: &Self) -> Result<(), Error> {
        if self != current {
            return Err(Error::new(
                "paper-changed",
                "Printer settings changed. Check the paper and print again.",
            ));
        }
        Ok(())
    }
}

/// Rasterize the natural sheet only. Paper and margins affect destination pixels,
/// never the engine's render size or the queue retry budget.
pub(super) fn placement(
    page: &PageSize,
    paper: &Paper,
    orientation: Orientation,
    scaling: Scaling,
) -> Result<Place, Error> {
    let valid_axis = |dpi: f64, size: f64, span: f64, offset: f64| {
        dpi > 0.
            && span > 0.
            && (scaling != Scaling::ActualSize || (offset >= 0. && size >= offset + span))
    };
    if !valid_axis(paper.dpi.0, paper.size.0, paper.printable.0, paper.offset.0)
        || !valid_axis(paper.dpi.1, paper.size.1, paper.printable.1, paper.offset.1)
    {
        return Err(Error::new("paper-changed", "Invalid printer dimensions"));
    }
    let fit = |width_pts: f64, height_pts: f64| {
        let natural_w = width_pts / 72.0 * paper.dpi.0;
        let natural_h = height_pts / 72.0 * paper.dpi.1;
        let scale = (paper.printable.0 / natural_w).min(paper.printable.1 / natural_h);
        let scale = match scaling {
            Scaling::ShrinkToFit => scale.min(1.),
            Scaling::Fit => scale,
            Scaling::ActualSize => 1.,
        };
        (scale, (natural_w * scale, natural_h * scale))
    };
    let (upright, size) = fit(page.width_pts, page.height_pts);
    let (sideways, turned_size) = fit(page.height_pts, page.width_pts);
    // A gain of less than one percent is rounding, not a reason to turn a page.
    let fits =
        |size: (f64, f64)| size.0 <= paper.printable.0 + 1e-6 && size.1 <= paper.printable.1 + 1e-6;
    let physical = (paper.size.0 / paper.dpi.0, paper.size.1 / paper.dpi.1);
    let turned = match orientation {
        Orientation::Portrait => physical.0 > physical.1,
        Orientation::Landscape => physical.0 < physical.1,
        Orientation::Auto if scaling == Scaling::ActualSize => !fits(size) && fits(turned_size),
        Orientation::Auto => sideways > upright * 1.01,
    };
    let size = if turned { turned_size } else { size };
    if scaling == Scaling::ActualSize && !fits(size) {
        return Err(Error::new(
            "actual-size",
            "Actual size exceeds the printable area",
        ));
    }
    let middle = |paper: f64, offset: f64, printable: f64, size: f64| {
        if scaling == Scaling::ActualSize {
            return ((printable - size) / 2.).max(0.);
        }
        ((paper - size) / 2.0 - offset)
            .min(printable - size)
            .max(0.0)
    };
    Ok(Place {
        turned,
        origin: (
            middle(paper.size.0, paper.offset.0, paper.printable.0, size.0),
            middle(paper.size.1, paper.offset.1, paper.printable.1, size.1),
        ),
        size,
    })
}

/// Below this small text is soft on paper.
pub(super) const LEAST_DPI: u32 = 300;

/// The resolution to draw pages at: the printer's own. Above 600 dpi paper shows no more, while the
/// bitmap sent to the printer grows with the square.
pub(super) fn resolution(paper: &Paper) -> u32 {
    paper.dpi.0.max(paper.dpi.1).clamp(LEAST_DPI.into(), 600.) as u32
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

/// The rows of one strip, about a tenth of an inch at 600 dpi: the gaps between lines of text and
/// the margins are most of a page.
const STRIP: usize = 64;

/// The least length of a part in the coarser grid, where a page is scaled. Its edges are rounded in
/// the finer grid, which would make a line cut out alone up to half as dark or as wide again.
const ROOM: usize = 4;

/// What one page may take in the print queue at more than the least resolution. Text on white paper
/// stays below it at 600 dpi on A4, also with a line marked in colour; a coloured or tinted sheet
/// would take 35 to 104 MB.
pub(super) const QUEUE: usize = 24 << 20;

/// One direction of a page: its pixels, and the device pixels they are scaled to. A part is cut out
/// along the coarser of the two grids, with a little room around it. So it is scaled as within the
/// whole page, and a line of one pixel never shrinks to nothing.
struct Axis {
    pixels: usize,
    start: i32,
    device: usize,
}

impl Axis {
    fn new(pixels: u32, origin: f64, size: f64) -> Self {
        let start = origin.round() as i32;
        let end = (origin + size).round() as i32;
        Self {
            pixels: pixels as usize,
            start,
            device: (end - start).max(1) as usize,
        }
    }

    fn shrinks(&self) -> bool {
        self.device < self.pixels
    }

    /// The parts between these device edges, or between these pixels where the page is not shrunk.
    fn part(&self, coarse: Range<usize>) -> (Range<usize>, Range<i32>) {
        let map = |at: usize, from: usize, to: usize| (at * to + from / 2) / from;
        let (pixels, device) = if self.shrinks() {
            let pixel = |at| map(at, self.device, self.pixels);
            (pixel(coarse.start)..pixel(coarse.end), coarse)
        } else {
            let device = |at| map(at, self.pixels, self.device);
            (coarse.clone(), device(coarse.start)..device(coarse.end))
        };
        let on_paper = |at: usize| self.start + at as i32;
        (pixels, on_paper(device.start)..on_paper(device.end))
    }

    /// The part that holds `ink`.
    fn around(&self, ink: Range<usize>) -> (Range<usize>, Range<i32>) {
        if self.device == self.pixels {
            return self.part(ink);
        }
        let (ink, length) = if self.shrinks() {
            let first = ink.start * self.device / self.pixels;
            let end = (ink.end * self.device).div_ceil(self.pixels);
            (first..end, self.device)
        } else {
            (ink, self.pixels)
        };
        self.part(ink.start.saturating_sub(ROOM)..(ink.end + ROOM).min(length))
    }

    /// The whole length in parts of about `STRIP` pixels, each at the end of the one before.
    fn strips(&self) -> impl Iterator<Item = (Range<usize>, Range<i32>)> + '_ {
        let (length, step) = if self.shrinks() {
            (self.device, (STRIP * self.device / self.pixels).max(1))
        } else {
            (self.pixels, STRIP)
        };
        // A shorter rest belongs to the last strip.
        let count = ((length + step - ROOM.min(step)) / step).max(1);
        (0..count).map(move |at| {
            let end = if at + 1 == count {
                length
            } else {
                (at + 1) * step
            };
            self.part(at * step..end)
        })
    }
}

/// A part of the page with something on it.
#[derive(Debug, PartialEq)]
pub(super) struct Area {
    /// Its pixels in the page.
    pub(super) rows: Range<usize>,
    pub(super) columns: Range<usize>,
    /// Its device pixels in the printable area.
    pub(super) down: Range<i32>,
    pub(super) across: Range<i32>,
    pub(super) ink: Ink,
}

/// Lossless DIB formats. The printer gets a palette for both indexed formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub(super) enum Ink {
    BlackAndWhite = 1,
    Grey = 8,
    Colour = 24,
}

impl Area {
    /// The bytes of one row as they are sent, filled up to four.
    fn stride(&self) -> usize {
        (self.columns.len() * self.ink as usize).div_ceil(32) * 4
    }
}

impl Bitmap {
    fn depth(&self) -> usize {
        if self.grey { 1 } else { 3 }
    }

    /// The strips with something on them, without their white sides. The paper is white already, so
    /// the rest stays out of the print queue.
    pub(super) fn areas(&self, place: &Place) -> Vec<Area> {
        let depth = self.depth();
        let line = self.width as usize * depth;
        let stride = line.next_multiple_of(4);
        let width = Axis::new(self.width, place.origin.0, place.size.0);
        let height = Axis::new(self.height, place.origin.1, place.size.1);
        let mut areas = Vec::new();
        for (rows, down) in height.strips() {
            let strip = &self.rows[rows.start * stride..rows.end * stride];
            let (mut left, mut right) = (line, 0);
            for row in strip.chunks_exact(stride).map(|row| &row[..line]) {
                if let Some(first) = row.iter().position(|&level| level != 255) {
                    let last = row.iter().rposition(|&level| level != 255);
                    left = left.min(first);
                    right = right.max(last.unwrap_or(first) + 1);
                }
            }
            if left < right {
                let (columns, across) = width.around(left / depth..right.div_ceil(depth));
                let bytes = columns.start * depth..columns.end * depth;
                let grey = self.grey
                    || strip.chunks_exact(stride).all(|row| {
                        let pixels = row[bytes.clone()].as_chunks::<3>().0;
                        pixels
                            .iter()
                            .all(|[blue, green, red]| blue == green && green == red)
                    });
                let ink = if !grey {
                    Ink::Colour
                } else if strip.chunks_exact(stride).all(|row| {
                    row[bytes.clone()]
                        .iter()
                        .step_by(depth)
                        .all(|&v| v == 0 || v == 255)
                }) {
                    Ink::BlackAndWhite
                } else {
                    Ink::Grey
                };
                areas.push(Area {
                    rows,
                    columns,
                    down,
                    across,
                    ink,
                });
            }
        }
        areas
    }

    /// The bytes of one area, each row filled up to four bytes.
    pub(super) fn cut(&self, area: &Area) -> Vec<u8> {
        let depth = self.depth();
        let stride = (self.width as usize * depth).next_multiple_of(4);
        let line = area.columns.len() * depth;
        let mut bytes = vec![0; area.stride() * area.rows.len()];
        for (row, to) in area.rows.clone().zip(bytes.chunks_exact_mut(area.stride())) {
            let from = row * stride + area.columns.start * depth;
            let from = &self.rows[from..from + line];
            match area.ink {
                Ink::BlackAndWhite => {
                    // DIB rows start at the high bit. Palette index 1 is white.
                    for (x, &level) in from.iter().step_by(depth).enumerate() {
                        to[x / 8] |= level & (0x80 >> (x % 8));
                    }
                }
                Ink::Grey if !self.grey => {
                    for (&[level, ..], to) in from.as_chunks::<3>().0.iter().zip(to) {
                        *to = level;
                    }
                }
                Ink::Grey | Ink::Colour => to[..line].copy_from_slice(from),
            }
        }
        bytes
    }

    /// What the areas take in the print queue.
    pub(super) fn queued(areas: &[Area]) -> usize {
        areas
            .iter()
            .map(|area| area.stride() * area.rows.len())
            .sum()
    }
}

pub(super) fn check(stop: &Stop) -> Result<(), Error> {
    if stop.stopped() {
        return Err(Error::new("cancelled", "the print job was cancelled"));
    }
    Ok(())
}

/// Draws one sheet after the other. `page` answers whether it took the sheet; one that would fill
/// the print queue is drawn again at the least resolution.
pub(super) fn draw(
    sheets: u32,
    requested: u32,
    stop: &Stop,
    mut run: impl FnMut(&Scratch, Value) -> Result<Outcome, Error>,
    mut page: impl FnMut(&[u8], &PageSize, u32) -> Result<bool, Error>,
) -> Result<Option<Reduction>, Error> {
    let mut reduction = Reduction {
        sheets: 0,
        lowest_dpi: requested,
    };
    check(stop)?;
    for number in 1..=sheets {
        for dpi in [requested, LEAST_DPI] {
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
                dpi_clamped,
            } = serde_json::from_value(outcome.report)
                .map_err(|error| Error::new("protocol", error))?;
            // The engine limits large sheets independently of the print queue.
            // A second request at 300 dpi cannot improve a 164 dpi raster.
            let used = dpi_clamped.map_or(dpi, |limit| limit.used_dpi);
            let mut file = File::open(stream)?;
            if !(1..=dpi).contains(&used)
                || part.offset != 0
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
            let taken = page(&png, &size, used)?;
            check(stop)?;
            if taken {
                if used < requested {
                    reduction.sheets += 1;
                    reduction.lowest_dpi = reduction.lowest_dpi.min(used);
                }
                break;
            }
            if used <= LEAST_DPI {
                return Err(Error::new("printer", "the printer refused the sheet"));
            }
        }
    }
    Ok((reduction.sheets > 0).then_some(reduction))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn place(page: &PageSize, paper: &Paper) -> Place {
        placement(page, paper, Orientation::Auto, Scaling::ShrinkToFit).unwrap()
    }

    #[test]
    fn actual_size_centres_within_margins_and_refuses_clipping_or_changed_metrics() {
        let paper = a4();
        let actual = |p: &PageSize| placement(p, &paper, Orientation::Auto, Scaling::ActualSize);
        let ruler = actual(&page(500., 780.)).unwrap();
        assert!((ruler.origin.1 - 58.).abs() < 1e-6);
        assert_eq!(ruler.size.1, 6500.);
        assert!(actual(&page(575., 570.)).unwrap().turned);
        assert_eq!(actual(&page(800., 900.)).unwrap_err().code, "actual-size");
        paper.verify(&a4()).unwrap();
        for changed in [
            Paper {
                offset: (101., 100.),
                ..a4()
            },
            Paper {
                printable: (4759., 6616.),
                ..a4()
            },
            Paper {
                dpi: (300., 600.),
                ..a4()
            },
            Paper {
                size: (5100., 6600.),
                ..a4()
            },
        ] {
            assert_eq!(paper.verify(&changed).unwrap_err().code, "paper-changed");
        }
        let invalid = Paper {
            size: (0., 0.),
            ..a4()
        };
        assert!(
            placement(
                &page(100., 100.),
                &invalid,
                Orientation::Auto,
                Scaling::ActualSize
            )
            .is_err()
        );
    }

    #[test]
    fn a_large_sheet_does_not_lower_letter_resolution_or_move_its_centre() {
        let paper = Paper {
            dpi: (600., 600.),
            size: (9600., 13800.),
            printable: (9600., 13800.),
            offset: (0., 0.),
        };
        let letter = page(612., 792.);
        let placed = place(&letter, &paper);
        assert_eq!(resolution(&paper), 600);
        assert_eq!(placed.size, (5100., 6600.));
        assert_eq!(placed.origin, (2250., 3600.));
        let fit = placement(&letter, &paper, Orientation::Portrait, Scaling::Fit).unwrap();
        assert_eq!(fit.size.0, 9600.);
        let landscape =
            placement(&letter, &paper, Orientation::Landscape, Scaling::ActualSize).unwrap();
        assert_eq!(landscape.size, (6600., 5100.));
    }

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

    /// Where a page goes that is printed pixel by pixel.
    fn unscaled(page: &Bitmap) -> Place {
        Place {
            turned: false,
            origin: (0., 0.),
            size: (page.width.into(), page.height.into()),
        }
    }

    #[test]
    fn white_paper_stays_out_of_the_print_queue() {
        let strip = STRIP as u32;
        let mut page = image::RgbImage::from_pixel(9, strip * 3 + 7, image::Rgb([255; 3]));
        let white = bitmap(&encoded(&page), false).unwrap();
        assert!(white.areas(&unscaled(&white)).is_empty());
        page.put_pixel(4, strip, image::Rgb([0; 3]));
        page.put_pixel(6, strip + 1, image::Rgb([5; 3]));
        page.put_pixel(0, strip * 3 + 6, image::Rgb([9, 0, 0]));
        let page = bitmap(&encoded(&page), false).unwrap();
        let areas = page.areas(&unscaled(&page));
        assert_eq!(
            areas,
            [
                Area {
                    rows: STRIP..STRIP * 2,
                    columns: 4..7,
                    down: STRIP as i32..STRIP as i32 * 2,
                    across: 4..7,
                    ink: Ink::Grey,
                },
                Area {
                    rows: STRIP * 3..STRIP * 3 + 7,
                    columns: 0..1,
                    down: STRIP as i32 * 3..STRIP as i32 * 3 + 7,
                    across: 0..1,
                    ink: Ink::Colour,
                },
            ]
        );
        // Three grey pixels, filled up to four bytes; then one of three bytes, filled up to four.
        assert_eq!(Bitmap::queued(&areas), STRIP * 4 + 7 * 4);
        let bytes = page.cut(&areas[0]);
        assert_eq!(bytes.len(), STRIP * 4);
        assert_eq!(bytes[..8], [0, 255, 255, 0, 255, 255, 5, 0]);
        assert_eq!(page.cut(&areas[1])[24..], [0, 0, 9, 0]);
    }

    // Decode the indexed DIB as the printer would, so geometry comparisons
    // still see every pixel, independently of bit packing and row padding.
    fn levels(page: &Bitmap, area: &Area) -> Vec<u8> {
        let mut pixels = Vec::new();
        for row in page.cut(area).chunks_exact(area.stride()) {
            match area.ink {
                Ink::BlackAndWhite => {
                    for x in 0..area.columns.len() {
                        pixels.push(((row[x / 8] >> (7 - x % 8)) & 1) * 255);
                    }
                }
                Ink::Grey => pixels.extend_from_slice(&row[..area.columns.len()]),
                Ink::Colour => panic!("expected an indexed strip"),
            }
        }
        pixels
    }

    #[test]
    fn a_dense_black_and_white_scan_fits_the_queue_at_600_dpi() {
        let (width, height) = (4960, 7016);
        let mut rows = vec![0; width * height];
        // Both outer edges carry ink, so no blank margins can save this page.
        for row in rows.chunks_exact_mut(width) {
            for x in (1..width - 1).step_by(2) {
                row[x] = 255;
            }
        }
        let page = Bitmap {
            width: width as u32,
            height: height as u32,
            grey: true,
            rows,
        };
        let areas = page.areas(&unscaled(&page));
        assert!(page.rows.len() > QUEUE);
        assert_eq!(Bitmap::queued(&areas), 620 * height);
        assert!(Bitmap::queued(&areas) < QUEUE);
        for area in &areas {
            assert_eq!(
                levels(&page, area),
                &page.rows[area.rows.start * width..area.rows.end * width]
            );
        }
    }

    #[test]
    fn packed_strips_keep_partial_bytes_and_leave_grey_and_colour_intact() {
        let mut image = image::RgbImage::from_pixel(13, 3 * STRIP as u32, image::Rgb([255; 3]));
        for x in [1, 3, 10] {
            image.put_pixel(x, 0, image::Rgb([0; 3]));
        }
        image.put_pixel(5, STRIP as u32, image::Rgb([1; 3]));
        image.put_pixel(6, 2 * STRIP as u32, image::Rgb([255, 0, 0]));
        let page = bitmap(&encoded(&image), false).unwrap();
        let areas = page.areas(&unscaled(&page));
        assert_eq!(areas.len(), 3);
        assert_eq!(areas[0].columns, 1..11);
        assert_eq!(areas[0].ink, Ink::BlackAndWhite);
        assert_eq!(
            &page.cut(&areas[0])[..8],
            &[0x5f, 0x80, 0, 0, 0xff, 0xc0, 0, 0]
        );
        assert_eq!(areas[1].ink, Ink::Grey);
        assert_eq!(&page.cut(&areas[1])[..4], &[1, 0, 0, 0]);
        assert_eq!(areas[2].ink, Ink::Colour);
        assert_eq!(&page.cut(&areas[2])[..4], &[0, 0, 255, 0]);
    }

    /// The same black mark, printed from a page of 600 and of 300 dpi, upright and turned: it stands
    /// where the whole page would put it, within a pixel of the page.
    #[test]
    fn neither_the_resolution_nor_white_left_out_moves_anything() {
        let plotter = Paper {
            dpi: (600., 600.),
            size: (9600., 13800.),
            printable: (9600., 13800.),
            offset: (0., 0.),
        };
        for (width, height, paper) in [
            (595.28, 841.89, a4()),
            (841.89, 595.28, a4()),
            (300., 200., a4()),
            (612., 792., plotter),
        ] {
            let place = place(&page(width, height), &paper);
            // The mark in inches from the left and the top of the page as it lies on the paper.
            let mark = [(1.5, 2.25), (1., 1.5)];
            let upright = if place.turned {
                (height, width)
            } else {
                (width, height)
            };
            for dpi in [600., LEAST_DPI as f64] {
                let pixels = |points: f64| (points / 72. * dpi).round() as u32;
                let (across, down) = (pixels(upright.0), pixels(upright.1));
                let stride = (across as usize).next_multiple_of(4);
                let mut rows = vec![255; stride * down as usize];
                let edge = |inches: f64| (inches * dpi) as usize;
                for y in edge(mark[1].0)..edge(mark[1].1) {
                    rows[y * stride..][edge(mark[0].0)..edge(mark[0].1)].fill(0);
                }
                let page = Bitmap {
                    width: across,
                    height: down,
                    grey: true,
                    rows,
                };
                let areas = page.areas(&place);
                let scale = place.size.0 / (upright.0 / 72.);
                let near = |found: i32, origin: f64, inches: f64| {
                    let wanted = origin + inches * scale;
                    assert!(
                        (f64::from(found) - wanted).abs() <= 2.,
                        "{dpi} dpi: {found}, not {wanted}"
                    );
                };
                for area in &areas {
                    // Where the ink of this strip starts and ends, on the paper.
                    let bytes = levels(&page, area);
                    let row = bytes
                        .chunks(area.columns.len())
                        .find(|row| row.contains(&0))
                        .unwrap();

                    let on_paper = |column: usize| {
                        area.across.start + (column * area.across.len() / row.len()) as i32
                    };
                    let first = row.iter().position(|&level| level == 0).unwrap();
                    let last = row.iter().rposition(|&level| level == 0).unwrap();
                    near(on_paper(first), place.origin.0, mark[0].0);
                    near(on_paper(last + 1), place.origin.0, mark[0].1);
                }
                for pair in areas.windows(2) {
                    assert_eq!(pair[0].rows.end, pair[1].rows.start);
                    assert_eq!(pair[0].down.end, pair[1].down.start, "no gap");
                }
                // The first row with ink in the first strip.
                let first = &areas[0];
                let bytes = levels(&page, first);
                let ink = bytes
                    .chunks(first.columns.len())
                    .position(|row| row.contains(&0))
                    .unwrap();
                let ink = ink * first.down.len() / first.rows.len();
                near(first.down.start + ink as i32, place.origin.1, mark[1].0);
            }
        }
    }

    /// The device pixels of `size` as the printer shows them: each the mean of the pixels it covers.
    fn printed(page: &Bitmap, areas: &[Area], size: (usize, usize)) -> Vec<f64> {
        let mut paper = vec![255.; size.0 * size.1];
        // How much of pixel `from` the device pixel `to` covers, of `pixels` scaled to `device`.
        let covers = |from: usize, pixels: usize, to: usize, device: usize| {
            let scale = pixels as f64 / device as f64;
            let end = ((to + 1) as f64 * scale).min((from + 1) as f64);
            (end - (to as f64 * scale).max(from as f64)).max(0.) / scale
        };
        for area in areas {
            let bytes = levels(page, area);
            let (rows, columns) = (area.rows.len(), area.columns.len());
            let (down, across) = (area.down.len(), area.across.len());
            for y in 0..down {
                for x in 0..across {
                    let mut level = 0.;
                    for row in y * rows / down..((y + 1) * rows).div_ceil(down) {
                        let high = covers(row, rows, y, down);
                        if high > 0. {
                            for column in x * columns / across..((x + 1) * columns).div_ceil(across)
                            {
                                let wide = covers(column, columns, x, across);
                                level += high * wide * f64::from(bytes[row * columns + column]);
                            }
                        }
                    }
                    let at = (area.down.start as usize + y) * size.0;
                    paper[at + area.across.start as usize + x] = level;
                }
            }
        }
        paper
    }

    /// A rule of one pixel, upright and lying, at each place a rounding can meet it, on pages printed
    /// smaller, as large and larger than their pixels: it is on the paper, where the whole page has it.
    #[test]
    fn a_rule_of_one_pixel_is_printed_as_in_the_whole_page() {
        let (width, height) = (100_usize, 2 * STRIP + 2);
        for (across, down) in [
            (width / 2, height / 2),
            (width / 2 + 1, height / 2 + 1),
            (width / 3, height / 3),
            (width * 7 / 10, height * 7 / 10),
            (width, height),
            (width * 3 / 2, height * 3 / 2),
            (width * 2, height * 2),
        ] {
            let paper = (across + 3, down + 2);
            let place = Place {
                turned: false,
                origin: (2.4, 1.4),
                size: (across as f64, down as f64),
            };
            let stride = width.next_multiple_of(4);
            // Across the middle and the end of the page, and across the seam of its strips.
            let upright = (40..49).chain([0, width - 1]);
            let lying = (STRIP - 5..STRIP + 5).chain([0, height - 1]);
            let rules = upright
                .map(|x| (x..x + 1, 20..90))
                .chain(lying.map(|y| (10..60, y..y + 1)));
            for (columns, lines) in rules {
                let mut rows = vec![255; stride * height];
                for y in lines.clone() {
                    rows[y * stride..][columns.clone()].fill(0);
                }
                let page = Bitmap {
                    width: width as u32,
                    height: height as u32,
                    grey: true,
                    rows,
                };
                let whole = Area {
                    rows: 0..height,
                    columns: 0..width,
                    down: 1..1 + down as i32,
                    across: 2..2 + across as i32,
                    ink: Ink::Grey,
                };
                let case = format!("{columns:?} {lines:?} on {across} x {down}");
                let wanted = printed(&page, &[whole], paper);
                let areas = page.areas(&place);
                assert!(!areas.is_empty(), "{case}");
                assert!(
                    areas
                        .iter()
                        .all(|area| !area.across.is_empty() && !area.down.is_empty()),
                    "{case}: {areas:?}"
                );
                let found = printed(&page, &areas, paper);
                let ink = |paper: &[f64]| paper.iter().map(|level| 255. - level).sum::<f64>();
                let (all, cut) = (ink(&wanted), ink(&found));
                assert!((all - cut).abs() < all / 8., "{case}: {cut} of {all}");
                // No ink further than one device pixel from where the whole page has it.
                for (at, _) in found.iter().enumerate().filter(|(_, level)| **level < 250.) {
                    let (x, y) = (at % paper.0, at / paper.0);
                    let near = (y.saturating_sub(1)..(y + 2).min(paper.1)).any(|y| {
                        (x.saturating_sub(1)..(x + 2).min(paper.0))
                            .any(|x| wanted[y * paper.0 + x] < 255.)
                    });
                    assert!(near, "{case}: ink at {x}, {y}");
                }
                // At half the size and at its own size nothing differs at all.
                if width.is_multiple_of(across) && height.is_multiple_of(down) {
                    assert_eq!(found, wanted, "{case}");
                }
            }
        }
    }

    /// A printed page of 45 lines on A4 at 600 dpi goes to the printer sharp; one with a tinted
    /// background does not, and at 300 dpi even a sheet full of colour is a quarter of before.
    #[test]
    fn only_a_page_that_would_fill_the_queue_loses_resolution() {
        let page = |dpi: u32, paper: u8, colour: bool| {
            let (width, height) = (dpi * 827 / 100, dpi * 1169 / 100);
            let line = dpi / 6;
            let rows = (0..width * height).flat_map(|at| {
                let (x, y) = (at % width, at / width);
                let text = (dpi..width - dpi).contains(&x)
                    && (dpi..height - dpi).contains(&y)
                    && y % line < line * 6 / 10;
                let level = if text { 0 } else { paper };
                // Black or grey strips of a coloured page would be sent as grey.
                let blue = if colour && level != 255 { 200 } else { level };
                std::iter::once(blue).chain(std::iter::repeat_n(level, if colour { 2 } else { 0 }))
            });
            let stride = (width as usize * if colour { 3 } else { 1 }).next_multiple_of(4);
            let mut padded = Vec::with_capacity(stride * height as usize);
            for level in rows {
                padded.push(level);
                if padded.len() % stride == width as usize * if colour { 3 } else { 1 } {
                    padded.resize(padded.len().next_multiple_of(stride), 0);
                }
            }
            let page = Bitmap {
                width,
                height,
                grey: !colour,
                rows: padded,
            };
            Bitmap::queued(&page.areas(&unscaled(&page)))
        };
        assert!(page(600, 255, false) < QUEUE, "text on white paper");
        assert!(page(600, 240, false) > QUEUE, "a tinted scan");
        assert!(page(600, 255, true) > QUEUE, "coloured text");
        assert!(page(600, 240, true) > QUEUE, "a sheet full of colour");
        assert!(page(300, 240, false) < 9 << 20);
        assert!(page(300, 240, true) < 27 << 20);
    }

    /// A4 at 600 dpi with 60 lines of text from edge to edge of the type area, one of them marked in yellow.
    #[test]
    fn a_marked_line_makes_only_its_own_strips_coloured() {
        let (width, height) = (4960, 7016);
        let marked = 3000..3060;
        let mut page = image::RgbImage::from_pixel(width, height, image::Rgb([255; 3]));
        for y in 500..6500 {
            for x in 500..4400 {
                let ink = y % 100 < 60 && x % 7 < 3;
                if ink || marked.contains(&y) {
                    let mark = image::Rgb([255, 235, 60]);
                    page.put_pixel(x, y, if ink { image::Rgb([90; 3]) } else { mark });
                }
            }
        }
        let page = bitmap(&encoded(&page), false).unwrap();
        assert!(!page.grey);
        let areas = page.areas(&unscaled(&page));
        let coloured: Vec<_> = areas
            .iter()
            .filter(|area| area.ink == Ink::Colour)
            .collect();
        let strips = 3000 / STRIP..3059 / STRIP + 1;
        assert_eq!(coloured.len(), strips.len());
        assert_eq!(coloured[0].rows.start, strips.start * STRIP);
        assert!(Bitmap::queued(&areas) < QUEUE, "it keeps 600 dpi");
        let whole = |area: &Area| Area {
            rows: area.rows.clone(),
            columns: area.columns.clone(),
            down: area.down.clone(),
            across: area.across.clone(),
            ink: Ink::Colour,
        };
        assert!(Bitmap::queued(&areas.iter().map(whole).collect::<Vec<_>>()) > QUEUE);

        // The strips meet on the paper, whatever each of them is.
        let place = place(
            &PageSize {
                width_pts: 595.28,
                height_pts: 841.89,
            },
            &a4(),
        );
        let mut seams = 0;
        for pair in page.areas(&place).windows(2) {
            if pair[0].rows.end == pair[1].rows.start {
                assert_eq!(pair[0].down.end, pair[1].down.start, "no gap, no overlap");
                seams += usize::from(pair[0].ink != pair[1].ink);
            }
            if pair[0].columns == pair[1].columns {
                assert_eq!(pair[0].across, pair[1].across, "no shift");
            }
        }
        assert_eq!(seams, 2, "above and below the mark");

        // The grey ink has one value on both sides.
        for area in &areas {
            let bytes = page.cut(area);
            let depth = if area.ink == Ink::Colour { 3 } else { 1 };
            let row = (area.rows.clone())
                .position(|row| row >= 500 && row % 100 < 60)
                .unwrap();
            // The first column with ink is 504 (7 * 72), whatever the strip.
            let ink = row * area.stride() + (504 - area.columns.start) * depth;
            assert!(
                bytes[ink..ink + depth].iter().all(|&level| level == 90),
                "{area:?}"
            );
        }
    }

    #[test]
    fn a_sheet_that_is_not_taken_is_drawn_again_at_the_least_resolution() {
        let mut seen = Vec::new();

        let run = |scratch: &Scratch, job: Value| sheet_at(None, scratch, job);
        let reduction = draw(3, 600, &Stop::default(), run, |png, _, dpi| {
            let number = u32::from_be_bytes(png.try_into().unwrap());
            seen.push((number, dpi));
            Ok(number != 2 || dpi == LEAST_DPI)
        })
        .unwrap();
        assert_eq!(json!(reduction), json!({"sheets":1,"lowestDpi":300}));
        assert_eq!(seen, [(1, 600), (2, 600), (2, LEAST_DPI), (3, 600)]);
    }

    #[test]
    fn a_large_sheet_keeps_its_size_and_reports_only_the_resolution_actually_sent() {
        for requested in [300, 600] {
            let mut drawn = Vec::new();
            let reduction = draw(
                3,
                requested,
                &Stop::default(),
                |scratch, job| {
                    let large = job["options"]["pageNumbers"] == json!([2]);
                    let mut result = sheet_at(Some(requested), scratch, job)?;
                    if large {
                        result.report["pageSizes"] = json!([{"widthPts":3840., "heightPts":3200.}]);
                        result.report["dpiClamped"] = json!({
                            "requestedDpi":requested, "usedDpi":164, "pageCount":1
                        });
                    }
                    Ok(result)
                },
                |bytes, size, dpi| {
                    let number = u32::from_be_bytes(bytes.try_into().unwrap());
                    drawn.push((number, dpi));
                    if number == 2 {
                        assert_eq!(place(size, &a4()), place(&page(3840., 3200.), &a4()));
                        return Ok(dpi <= LEAST_DPI);
                    }
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(drawn, [(1, requested), (2, 164), (3, requested)]);
            assert_eq!(json!(reduction), json!({"sheets":1,"lowestDpi":164}));
        }
    }

    // Echo the requested sheet number as its content marker. A whole-book
    // request would exceed the engine's print budget on both fixtures.
    fn sheet(scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        sheet_at(Some(600), scratch, job)
    }

    fn sheet_at(dpi: Option<u32>, scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        assert_eq!(job["kind"], "image-export");
        let options = &job["options"];
        assert_eq!(options["print"], true);
        assert_eq!(options["format"], "png");
        assert!(dpi.is_none_or(|dpi| options["printDpi"] == dpi));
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
            draw(count, 600, &Stop::default(), sheet, |png, size, _| {
                assert_eq!((size.width_pts, size.height_pts), (595.28, 841.89));
                pages.push(u32::from_be_bytes(png.try_into().unwrap()));
                Ok(true)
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
            |_, _, _| {
                drawn += 1;
                Ok(true)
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
            |_, _, _| {
                stop.stop();
                Ok(true)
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
            ("dpiClamped", json!({"usedDpi":0})),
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
                |_, _, _| panic!("drew a malformed sheet"),
            );
            assert_eq!(result.unwrap_err().code, "protocol");
        }
    }
}
