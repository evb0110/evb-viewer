//! Windows GDI consumes one prepared sheet at a time. A few sheets share one
//! engine job, which draws them side by side. The engine's page and pixel
//! limits stay local to that group, even for a long print job.
use crate::{
    engine::{Error, JobBudget, Outcome, Scratch},
    jobs::Stop,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    ops::{Range, RangeInclusive},
};

/// The engine draws no more pages than this at once.
const MAX_GROUP: usize = 8;

/// The sheets one engine job draws side by side: as many as the engine gets
/// workers for from this budget, so little memory means a small group.
fn group_size(budget: JobBudget) -> u32 {
    budget.workers().min(MAX_GROUP) as u32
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
/// area, whose margins can differ from side to side. At its actual size a page is turned alike but
/// not shrunk, so one that is too large starts before the printable area and is cut on all sides.
pub(super) fn place(page: &PageSize, paper: &Paper, actual_size: bool) -> Place {
    let fit = |width_pts: f64, height_pts: f64| {
        let natural_w = width_pts / 72.0 * paper.dpi.0;
        let natural_h = height_pts / 72.0 * paper.dpi.1;
        let scale = (paper.printable.0 / natural_w)
            .min(paper.printable.1 / natural_h)
            .min(1.0);
        let printed = if actual_size { 1.0 } else { scale };
        (scale, (natural_w * printed, natural_h * printed))
    };
    let (upright, size) = fit(page.width_pts, page.height_pts);
    let (sideways, turned_size) = fit(page.height_pts, page.width_pts);
    // A gain of less than one percent is rounding, not a reason to turn a page.
    let turned = sideways > upright * 1.01;
    let size = if turned { turned_size } else { size };
    let middle = |paper: f64, offset: f64, printable: f64, size: f64| {
        let centred = (paper - size) / 2.0 - offset;
        if actual_size && size > printable {
            centred
        } else {
            centred.min(printable - size).max(0.0)
        }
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

/// Below this small text is soft on paper.
pub(super) const LEAST_DPI: u32 = 300;

/// The resolution to draw pages at: the printer's own. Above 600 dpi paper shows no more, while the
/// bitmap sent to the printer grows with the square. Pages larger than the paper are drawn as much
/// coarser as they are shrunk, the least shrunk one deciding. At their actual size none is shrunk.
pub(super) fn resolution(
    paper: &Paper,
    pages: impl Iterator<Item = PageSize>,
    actual_size: bool,
) -> u32 {
    let (across, down) = (paper.size.0 / paper.dpi.0, paper.size.1 / paper.dpi.1);
    let shrink = pages
        .map(|page| {
            let (width, height) = (page.width_pts / 72., page.height_pts / 72.);
            (across.max(down) / width.max(height)).min(across.min(down) / width.min(height))
        })
        .fold(if actual_size { 1. } else { 0. }, f64::max)
        .min(1.);
    let printer = paper.dpi.0.max(paper.dpi.1).clamp(LEAST_DPI.into(), 600.);
    (printer * shrink).round() as u32
}

/// Before cutting strips: rows from the top, each filled up to four bytes, either one grey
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
    /// Whether any of it lies in the printable area. Windows answers a strip that is cut off whole
    /// as it answers a failure.
    pub(super) fn prints_on(&self, paper: &Paper) -> bool {
        let inside =
            |part: &Range<i32>, length: f64| part.end > 0 && f64::from(part.start) < length;
        inside(&self.across, paper.printable.0) && inside(&self.down, paper.printable.1)
    }

    /// Windows rounds each row up to a whole number of 32-bit words.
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

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reduction {
    sheets: u32,
    lowest_dpi: u32,
    sheet_dpi: Vec<u32>,
}

/// Draws every sheet in order, a group of them in one engine job. `page`
/// answers whether it took the sheet; one that would fill the print queue is
/// drawn again alone at the least resolution. A group of heavy sheets can take
/// long, so `run` gets the question whether the print was cancelled and must
/// end the job at once when it was.
pub(super) fn draw(
    sheets: u32,
    dpi: u32,
    budget: JobBudget,
    stop: &Stop,
    mut run: impl FnMut(&Scratch, Value, &dyn Fn() -> bool) -> Result<Outcome, Error>,
    mut page: impl FnMut(&[u8], &PageSize, u32) -> Result<bool, Error>,
) -> Result<Option<Reduction>, Error> {
    let mut reduction = Reduction {
        sheets: 0,
        lowest_dpi: dpi,
        sheet_dpi: Vec::new(),
    };
    let step = group_size(budget);
    let mut first = 1;
    while first <= sheets {
        let last = sheets.min(first.saturating_add(step - 1));
        match rasterize(first..=last, dpi, stop, &mut run) {
            Ok(group) => group.draw(dpi, stop, &mut run, &mut page, &mut reduction)?,
            // Together they pass the engine's limit, which each keeps alone.
            Err(error) if error.code == "too-large" && first < last => {
                for number in first..=last {
                    rasterize(number..=number, dpi, stop, &mut run)?.draw(
                        dpi,
                        stop,
                        &mut run,
                        &mut page,
                        &mut reduction,
                    )?;
                }
            }
            Err(error) => return Err(error),
        }
        if last == sheets {
            break;
        }
        first = last + 1;
    }
    check(stop)?;
    Ok((reduction.sheets > 0).then_some(reduction))
}

/// The drawn sheets of one engine job, in the order of the document.
struct Group {
    // Closed before the scratch below removes it.
    file: File,
    clamped: bool,
    sheets: Vec<(u32, u64, PageSize)>,
    // Each engine job owns its own output and checkpoints. Both go before the
    // next group starts, leaving the prepared PDF alone.
    _scratch: Scratch,
}

fn rasterize(
    numbers: RangeInclusive<u32>,
    dpi: u32,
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
                "print": true, "printDpi": dpi, "pageNumbers": numbers,
            },
        }),
        &|| stop.stopped(),
    )?;
    check(stop)?;
    let stream = outcome
        .output
        .ok_or_else(|| Error::new("protocol", "the print raster has no output"))?;
    let clamped = outcome.report.get("dpiClamped").is_some();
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
        clamped,
        sheets: numbers
            .into_iter()
            .zip(files.into_iter().map(|part| part.length))
            .zip(page_sizes)
            .map(|((number, length), size)| (number, length, size))
            .collect(),
        _scratch: scratch,
    })
}

// The engine reports only the lowest DPI for the group. Each PNG carries
// its own resolution in pixels per metre, including neighbouring full-size sheets.
fn sheet_dpi(bytes: &[u8], requested: u32) -> Result<u32, Error> {
    let reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .map_err(|error| Error::new("protocol", error))?;
    reader
        .info()
        .pixel_dims
        .filter(|d| d.unit == png::Unit::Meter && d.xppu == d.yppu)
        .map(|d| (f64::from(d.xppu) * 0.0254).round() as u32)
        .filter(|dpi| (1..=requested).contains(dpi))
        .ok_or_else(|| Error::new("protocol", "invalid print resolution"))
}

impl Group {
    fn draw(
        mut self,
        dpi: u32,
        stop: &Stop,
        run: &mut impl FnMut(&Scratch, Value, &dyn Fn() -> bool) -> Result<Outcome, Error>,
        page: &mut impl FnMut(&[u8], &PageSize, u32) -> Result<bool, Error>,
        reduction: &mut Reduction,
    ) -> Result<(), Error> {
        for (number, length, size) in &self.sheets {
            check(stop)?;
            let mut png = vec![0; *length as usize];
            self.file.read_exact(&mut png)?;
            let mut used = if self.clamped {
                sheet_dpi(&png, dpi)?
            } else {
                dpi
            };
            let mut taken = page(&png, size, used)?;
            drop(png);
            check(stop)?;
            if !taken && used > LEAST_DPI {
                let mut retry = rasterize(*number..=*number, LEAST_DPI, stop, run)?;
                let (_, retry_length, retry_size) = &retry.sheets[0];
                let mut retry_png = vec![0; *retry_length as usize];
                retry.file.read_exact(&mut retry_png)?;
                // The same sheet already fit the engine limits above 300 dpi.
                used = LEAST_DPI;
                taken = page(&retry_png, retry_size, used)?;
                check(stop)?;
            }
            if !taken {
                return Err(Error::new("printer", "the printer refused the sheet"));
            }
            reduction.sheet_dpi.push(used);
            if used < dpi {
                reduction.sheets += 1;
                reduction.lowest_dpi = reduction.lowest_dpi.min(used);
            }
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
    fn place(page: &PageSize, paper: &Paper) -> Place {
        super::place(page, paper, false)
    }

    fn resolution(paper: &Paper, pages: impl Iterator<Item = PageSize>) -> u32 {
        super::resolution(paper, pages, false)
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

    /// The engine draws at most 64 million pixels, and reports a reduced resolution above that.
    #[test]
    fn a_pair_on_a4_is_drawn_like_an_a4_page_at_600_dpi() {
        // The sheet the engine makes of two A4 pages for printing.
        let sheet = || page(1221.83, 864.);
        let pixels =
            |dpi: u32| sheet().width_pts * sheet().height_pts * f64::from(dpi).powi(2) / 5184.;
        assert!(pixels(600) > 64e6);
        let dpi = resolution(&a4(), [sheet()].into_iter());
        assert_eq!(dpi, 413);
        let a4_page = 4960. * 7016.;
        assert!((pixels(dpi) / a4_page - 1.).abs() < 0.01);
        // A small page among them keeps its sharpness.
        assert_eq!(
            resolution(&a4(), [sheet(), page(300., 400.)].into_iter()),
            600
        );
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
    fn at_its_actual_size_an_inch_is_an_inch_and_what_is_too_large_is_cut_all_round() {
        let paper = a4();
        let actual = |width, height| super::place(&page(width, height), &paper, true);
        assert_eq!(actual(300., 200.), place(&page(300., 200.), &paper));
        // Twice A4, upright and turned: the middle of the page on the middle of the paper.
        for (width, height, turned) in [(1200., 1680., false), (1680., 1200., true)] {
            let large = actual(width, height);
            assert_eq!(large.turned, turned);
            assert_eq!(
                (large.size.0.round(), large.size.1.round()),
                (10000., 14000.)
            );
            assert_eq!(
                (large.origin.0.round(), large.origin.1.round()),
                (-2620., -3592.)
            );
            // Black all over. Only what meets the paper goes to the printer.
            let sheet = Bitmap {
                width: 1000,
                height: 1400,
                grey: true,
                rows: vec![0; 1000 * 1400],
            };
            let mut areas = sheet.areas(&large);
            let all = areas.len();
            areas.retain(|area| area.prints_on(&paper));
            assert!(areas.len() < all * 2 / 3);
            assert!(areas[0].down.start <= 0 && areas[0].down.end > 0);
            let last = &areas[areas.len() - 1].down;
            assert!(last.start < 6616 && last.end >= 6616);
        }
        let pages = || [page(1200., 1680.)].into_iter();
        assert_eq!(super::resolution(&paper, pages(), true), 600);
        assert!(resolution(&paper, pages()) < 600);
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
            let size = (dpi.0 * 210. / 25.4, dpi.1 * 297. / 25.4);
            let paper = Paper { dpi, size, ..a4() };
            let small = [page(300., 400.)].into_iter();
            assert_eq!(resolution(&paper, small), wish, "{dpi:?}");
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
        // Both outer edges carry ink, so no blank margins can save this page.
        let mut row = vec![0; width];
        for x in (1..width - 1).step_by(2) {
            row[x] = 255;
        }
        let page = Bitmap {
            width: width as u32,
            height: height as u32,
            grey: true,
            rows: row.repeat(height),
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
        for (width, height) in [(595.28, 841.89), (841.89, 595.28), (300., 200.)] {
            let place = place(&page(width, height), &a4());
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
            // The sheet has only two different rows, including the padding.
            let depth = if colour { 3 } else { 1 };
            let stride = (width as usize * depth).next_multiple_of(4);
            let row = |text: bool| {
                let mut bytes = vec![0; stride];
                for x in 0..width {
                    let level = if text && (dpi..width - dpi).contains(&x) {
                        0
                    } else {
                        paper
                    };
                    let start = x as usize * depth;
                    bytes[start..start + depth].fill(level);
                    // Black or grey strips of a coloured page would be sent as grey.
                    if colour && level != 255 {
                        bytes[start] = 200;
                    }
                }
                bytes
            };
            let (blank, ink) = (row(false), row(true));
            let mut padded = Vec::with_capacity(stride * height as usize);
            for y in 0..height {
                let text = (dpi..height - dpi).contains(&y) && y % line < line * 6 / 10;
                padded.extend_from_slice(if text { &ink } else { &blank });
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
        let row = |background: [u8; 3]| {
            let mut pixels = vec![255; width * 3];
            for x in 500..4400 {
                let pixel = if x % 7 < 3 { [90; 3] } else { background };
                pixels[3 * x..3 * x + 3].copy_from_slice(&pixel);
            }
            pixels
        };
        let blank = vec![255; width * 3];
        let ink = row([255; 3]);
        let marked = row([255, 235, 60]);
        let mut rows = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            rows.extend_from_slice(match y {
                3000..3060 => &marked,
                500..6500 if y % 100 < 60 => &ink,
                _ => &blank,
            });
        }
        let png = encoded(&image::RgbImage::from_raw(width as u32, height as u32, rows).unwrap());
        let page = bitmap(&png, false).unwrap();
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
        let mut places = Vec::new();
        let mut started = Vec::new();
        let run = |scratch: &Scratch, job: Value, _: &dyn Fn() -> bool| {
            started.push((
                numbers(&job),
                job["options"]["printDpi"].as_u64().unwrap() as u32,
            ));
            sheet_at(None, scratch, job)
        };
        let reduction = draw(
            3,
            600,
            budget(4, 4096),
            &Stop::default(),
            run,
            |png, size, dpi| {
                places.push(place(size, &a4()));
                let number = u32::from_be_bytes(png.try_into().unwrap());
                seen.push((number, dpi));
                Ok(number != 2 || dpi == LEAST_DPI)
            },
        );
        assert_eq!(
            json!(reduction.unwrap()),
            json!({"sheets":1,"lowestDpi":300,"sheetDpi":[600,300,600]})
        );
        assert_eq!(seen, [(1, 600), (2, 600), (2, LEAST_DPI), (3, 600)]);
        // Sheets 1..=3 ran in one group; only sheet 2 re-rendered at LEAST_DPI.
        assert_eq!(started, [(vec![1, 2, 3], 600), (vec![2], LEAST_DPI)]);
        assert!(places.iter().all(|place| *place == places[0]));
    }

    #[test]
    fn a_large_sheet_in_a_group_keeps_its_own_resolution_and_size() {
        for requested in [300, 600] {
            let mut drawn = Vec::new();
            let reduction = draw(
                3,
                requested,
                budget(4, 4096),
                &Stop::default(),
                |scratch, job, _| {
                    let mut bytes = Vec::new();
                    let mut files = Vec::new();
                    let mut sizes = Vec::new();
                    for n in numbers(&job) {
                        let (w, h, dpi) = if n == 2 {
                            (3840., 3200., 164)
                        } else {
                            (595., 842., requested)
                        };
                        let offset = bytes.len();
                        let ppm = (f64::from(dpi) / 0.0254).round() as u32;
                        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
                        encoder.set_pixel_dims(Some(png::PixelDimensions {
                            xppu: ppm,
                            yppu: ppm,
                            unit: png::Unit::Meter,
                        }));
                        encoder
                            .write_header()
                            .unwrap()
                            .write_image_data(&[n as u8])
                            .unwrap();
                        files.push(json!({"offset":offset, "length":bytes.len()-offset}));
                        sizes.push(json!({"widthPts":w, "heightPts":h}));
                    }
                    let path = scratch.path().join("output");
                    fs::write(&path, bytes)?;
                    Ok(Outcome {
                        output: Some(path),
                        report: json!({"files":files,"pageSizes":sizes,
                            "dpiClamped":{"requestedDpi":requested,"usedDpi":164,"pageCount":1}}),
                    })
                },
                |png, size, dpi| {
                    let number = bitmap(png, false)?.rows[0];
                    drawn.push((number, dpi));
                    if number == 2 {
                        assert_eq!((size.width_pts, size.height_pts), (3840., 3200.));
                        return Ok(dpi <= LEAST_DPI);
                    }
                    Ok(true)
                },
            );
            assert_eq!(drawn, [(1, requested), (2, 164), (3, requested)]);
            assert_eq!(
                json!(reduction.unwrap()),
                json!({"sheets":1,"lowestDpi":164,"sheetDpi":[requested,164,requested]})
            );
        }
    }

    #[test]
    fn refusing_a_sheet_at_the_minimum_resolution_fails_the_job() {
        for requested in [300, 600] {
            let result = draw(
                1,
                requested,
                budget(1, 4096),
                &Stop::default(),
                |scratch, job, _| sheet_at(None, scratch, job),
                |_, _, _| Ok(false),
            );
            assert_eq!(result.unwrap_err().code, "printer");
        }
    }

    #[test]
    fn cancelling_before_a_lower_resolution_retry_starts_no_job() {
        let stop = Stop::default();
        let mut started = 0;
        let result = draw(
            3,
            600,
            budget(4, 4096),
            &stop,
            |scratch, job, _| {
                started += 1;
                sheet_at(None, scratch, job)
            },
            |_, _, _| {
                stop.stop();
                Ok(false)
            },
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!(started, 1);
    }

    // Echo each requested sheet number as its content marker. Like the engine,
    // refuse a job whose sheets pass the print budget together.
    fn sheet(scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        sheet_at(Some(600), scratch, job)
    }

    fn sheet_at(dpi: Option<u32>, scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
        assert_eq!(job["kind"], "image-export");
        let options = &job["options"];
        assert_eq!(options["print"], true);
        assert_eq!(options["format"], "png");
        assert!(dpi.is_none_or(|dpi| options["printDpi"] == dpi));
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
                600,
                budget(cores, memory_mb),
                &Stop::default(),
                |scratch, job, _| {
                    started += 1;
                    sheet(scratch, job)
                },
                |png, size, _| {
                    assert_eq!((size.width_pts, size.height_pts), (595.28, 841.89));
                    pages.push(u32::from_be_bytes(png.try_into().unwrap()));
                    Ok(true)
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
            600,
            budget(4, 4096),
            &Stop::default(),
            |scratch, job, _| {
                let numbers = numbers(&job);
                if numbers.len() > 1 && numbers.contains(&3) {
                    return Err(Error::new("too-large", "too many pixels"));
                }
                sheet(scratch, job)
            },
            |png, _, _| {
                pages.push(u32::from_be_bytes(png.try_into().unwrap()));
                Ok(true)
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
            600,
            budget(2, 4096),
            &Stop::default(),
            |scratch, job, _| {
                if numbers(&job).contains(&4) {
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
    fn cancelling_between_sheets_stops_before_the_next_one() {
        let stop = Stop::default();
        let (mut rendered, mut drawn) = (0, 0);
        let result = draw(
            21,
            600,
            budget(4, 4096),
            &stop,
            |scratch, job, _| {
                rendered += 1;
                sheet(scratch, job)
            },
            |_, _, _| {
                drawn += 1;
                stop.stop();
                Ok(true)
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
            600,
            budget(4, 4096),
            &stop,
            |_, _, stopped| {
                started += 1;
                assert!(!stopped());
                stop.stop();
                assert!(stopped(), "the running job is not told of the cancel");
                Err(Error::new("cancelled", "the engine was stopped"))
            },
            |_, _, _| panic!("drew a sheet of a cancelled print"),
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
            600,
            budget(8, 4096),
            &stop,
            |_, _, _| {
                started += 1;
                stop.stop();
                Err(Error::new("too-large", "too many pixels"))
            },
            |_, _, _| panic!("drew a sheet of a cancelled print"),
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!(started, 1);
    }

    #[test]
    fn cancelling_during_the_last_sheet_cancels_the_document() {
        let stop = Stop::default();
        let result = draw(
            1,
            600,
            budget(1, 4096),
            &stop,
            |scratch, job, _| sheet(scratch, job),
            |_, _, _| {
                stop.stop();
                Ok(true)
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
            ("dpiClamped", json!({"usedDpi":0})),
            ("pageSizes", json!([])),
            ("pageSizes", json!([{"widthPts":0,"heightPts":1}])),
        ] {
            let result = draw(
                1,
                600,
                budget(1, 4096),
                &Stop::default(),
                |scratch, job, _| {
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
