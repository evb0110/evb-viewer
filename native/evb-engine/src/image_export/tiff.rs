//! Classic TIFF on a forward-only sink. Compress each page once, plan parts
//! from actual strip sizes, then emit IFDs with their final absolute offsets.
use super::{ExportOptions, ExportReport, RasterSize, Result};
use evb_native_support::job::Host;
use evb_raster_io::{encode_tiff_strip_deflate, inflate_tiff_strip};
use serde::{Deserialize, Serialize};
use std::io::Write;

const HEADER: &[u8] = b"MM\x00*\x00\x00\x00\x08";
pub(super) const ROWS: u32 = 64;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Samples {
    Binary,
    Gray,
    GrayAlpha,
    Rgb,
    #[default]
    Rgba,
}

impl Samples {
    fn of(rgba: &[u8]) -> Self {
        let mut gray = true;
        let mut opaque = true;
        let mut binary = true;
        for pixel in rgba.chunks_exact(4) {
            gray &= pixel[0] == pixel[1] && pixel[0] == pixel[2];
            opaque &= pixel[3] == 255;
            binary &= matches!(pixel[0], 0 | 255);
        }
        match (gray, opaque, binary) {
            (true, true, true) => Self::Binary,
            (true, true, false) => Self::Gray,
            (true, false, _) => Self::GrayAlpha,
            (false, true, _) => Self::Rgb,
            (false, false, _) => Self::Rgba,
        }
    }

    fn channels(self) -> usize {
        match self {
            Self::Binary | Self::Gray => 1,
            Self::GrayAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    fn alpha(self) -> bool {
        matches!(self, Self::GrayAlpha | Self::Rgba)
    }

    fn color(self) -> bool {
        matches!(self, Self::Rgb | Self::Rgba)
    }

    fn union(self, other: Self) -> Self {
        match (self.color() || other.color(), self.alpha() || other.alpha()) {
            (true, true) => Self::Rgba,
            (true, false) => Self::Rgb,
            (false, true) => Self::GrayAlpha,
            (false, false) if self == Self::Binary && other == Self::Binary => Self::Binary,
            (false, false) => Self::Gray,
        }
    }

    fn row_bytes(self, width: usize) -> usize {
        if self == Self::Binary {
            width.div_ceil(8)
        } else {
            width * self.channels()
        }
    }

    fn encode(self, width: usize, rows: usize, rgba: &[u8]) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        let packed = if self == Self::Rgba {
            rgba
        } else {
            data.reserve_exact(self.row_bytes(width) * rows);
            for row in rgba.chunks_exact(width * 4) {
                if self == Self::Binary {
                    for group in row.chunks(32) {
                        let mut byte = 0;
                        for (i, pixel) in group.chunks_exact(4).enumerate() {
                            byte |= (pixel[0] / 255) << (7 - i);
                        }
                        data.push(byte);
                    }
                } else {
                    for pixel in row.chunks_exact(4) {
                        data.push(pixel[0]);
                        if self.color() {
                            data.extend_from_slice(&pixel[1..3]);
                        }
                        if self.alpha() {
                            data.push(pixel[3]);
                        }
                    }
                }
            }
            &data
        };
        Ok(encode_tiff_strip_deflate(
            width,
            rows,
            self.channels(),
            self == Self::Binary,
            packed,
        )?)
    }

    fn widen(self, target: Self, width: usize, rows: usize, strip: Vec<u8>) -> Result<Vec<u8>> {
        if self == target {
            return Ok(strip);
        }
        let packed = inflate_tiff_strip(
            &strip,
            self.row_bytes(width),
            rows,
            self.channels(),
            self == Self::Binary,
        )?;
        let mut rgba = Vec::with_capacity(width * rows * 4);
        for row in packed.chunks_exact(self.row_bytes(width)) {
            for x in 0..width {
                if self == Self::Binary {
                    let gray = ((row[x / 8] >> (7 - x % 8)) & 1) * 255;
                    rgba.extend_from_slice(&[gray, gray, gray, 255]);
                } else {
                    let pixel = &row[x * self.channels()..][..self.channels()];
                    if self.color() {
                        rgba.extend_from_slice(&pixel[..3]);
                    } else {
                        rgba.extend_from_slice(&[pixel[0]; 3]);
                    }
                    rgba.push(if self.alpha() {
                        pixel[self.channels() - 1]
                    } else {
                        255
                    });
                }
            }
        }
        target.encode(width, rows, &rgba)
    }
}

#[derive(Serialize, Deserialize)]
struct Strips {
    size: RasterSize,
    lengths: Vec<u32>,
    #[serde(default)]
    samples: Samples,
}

pub(super) struct StripEncoder {
    size: RasterSize,
    single: bool,
    samples: Samples,
    strips: Vec<(Samples, Vec<u8>)>,
    pending: Vec<u8>,
}

impl StripEncoder {
    pub(super) fn new(size: RasterSize, single: bool) -> Self {
        Self {
            size,
            single,
            samples: if single {
                Samples::Rgba
            } else {
                Samples::Binary
            },
            strips: Vec::new(),
            pending: Vec::new(),
        }
    }

    fn push_strip(&mut self, rgba: &[u8]) -> Result<()> {
        let width = self.size.width as usize;
        let rows = rgba.len() / (width * 4);
        // Only widen the already compressed earlier strips if something later
        // on the page requires it. No second render or full raster is needed.
        if self.samples != Samples::Rgba {
            self.samples = self.samples.union(Samples::of(rgba));
        }
        self.strips
            .push((self.samples, self.samples.encode(width, rows, rgba)?));
        Ok(())
    }

    pub(super) fn push_rgba_rows(&mut self, rgba: &[u8]) -> Result<()> {
        let strip_bytes = self.size.width as usize * 4 * ROWS as usize;
        let mut remaining = rgba;
        if !self.pending.is_empty() {
            let take = remaining.len().min(strip_bytes - self.pending.len());
            self.pending.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
            if self.pending.len() == strip_bytes {
                let pending = std::mem::take(&mut self.pending);
                self.push_strip(&pending)?;
            }
        }
        let mut chunks = remaining.chunks_exact(strip_bytes);
        for chunk in &mut chunks {
            self.push_strip(chunk)?;
        }
        self.pending.extend_from_slice(chunks.remainder());
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Vec<u8>> {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            self.push_strip(&pending)?;
        }
        let mut lengths = Vec::with_capacity(self.strips.len());
        let mut data = Vec::new();
        for (index, (samples, strip)) in self.strips.into_iter().enumerate() {
            let rows = ROWS.min(self.size.height - index as u32 * ROWS);
            let strip =
                samples.widen(self.samples, self.size.width as usize, rows as usize, strip)?;
            lengths.push(strip.len().try_into()?);
            data.extend_from_slice(&strip);
        }
        if !data.len().is_multiple_of(2) {
            data.push(0);
        }
        let strips = Strips {
            size: self.size,
            lengths,
            samples: self.samples,
        };
        let mut bytes = Vec::new();
        if self.single {
            bytes.extend_from_slice(HEADER);
            strips.write(&mut bytes, HEADER.len() as u32, 0)?;
        } else {
            serde_json::to_writer(&mut bytes, &strips)?;
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(&data);
        Ok(bytes)
    }
}

pub(super) struct Frame {
    name: String,
    strips: Strips,
    start: usize,
    length: u32,
}

pub(super) fn encode(size: RasterSize, rgba: &[u8], single: bool) -> Result<Vec<u8>> {
    let mut encoder = StripEncoder::new(size, single);
    encoder.push_rgba_rows(rgba)?;
    encoder.finish()
}

impl Frame {
    pub(super) fn from_checkpoint(name: String, bytes: &[u8]) -> Result<Self> {
        let end = bytes
            .iter()
            .position(|&b| b == b'\n')
            .ok_or("Incomplete TIFF checkpoint")?;
        let strips: Strips = serde_json::from_slice(&bytes[..end])?;
        let start = end + 1;
        let length = strips
            .header_len()
            .checked_add(u32::try_from(bytes.len() - start)?)
            .ok_or("A single page exceeds the TIFF offset limit")?;
        Ok(Self {
            name,
            strips,
            start,
            length,
        })
    }
}

impl Strips {
    fn field_count(&self) -> u16 {
        14 + u16::from(self.samples.alpha())
    }

    fn directory_len(&self) -> u32 {
        2 + 12 * u32::from(self.field_count()) + 4
    }

    fn bits_extra(&self) -> u32 {
        if self.samples.color() {
            8
        } else {
            0
        }
    }

    fn header_len(&self) -> u32 {
        self.directory_len()
            + self.bits_extra()
            + 16
            + if self.lengths.len() > 1 {
                self.lengths.len() as u32 * 8
            } else {
                0
            }
    }

    fn write(&self, out: &mut impl Write, at: u32, next: u32) -> Result<()> {
        let n = self.lengths.len() as u32;
        let extra = at + self.directory_len();
        let rationals = extra + self.bits_extra();
        let data = at + self.header_len();
        let offsets = if n == 1 { data } else { rationals + 16 };
        let counts = if n == 1 {
            self.lengths[0]
        } else {
            offsets + 4 * n
        };
        let channels = self.samples.channels() as u32;
        let bits = match self.samples {
            Samples::Binary => 1 << 16,
            Samples::Gray => 8 << 16,
            Samples::GrayAlpha => 0x00080008,
            _ => extra,
        };
        let fields: [(u16, u16, u32, u32); 14] = [
            (256, 4, 1, self.size.width),
            (257, 4, 1, self.size.height),
            (258, 3, channels, bits),
            (259, 3, 1, 8 << 16),
            (
                262,
                3,
                1,
                if self.samples.color() {
                    2 << 16
                } else {
                    1 << 16
                },
            ),
            (273, 4, n, offsets),
            (277, 3, 1, channels << 16),
            (278, 4, 1, ROWS.min(self.size.height)),
            (279, 4, n, counts),
            (282, 5, 1, rationals),
            (283, 5, 1, rationals + 8),
            (284, 3, 1, 1 << 16),
            (296, 3, 1, 2 << 16),
            (
                317,
                3,
                1,
                if self.samples == Samples::Binary {
                    1 << 16
                } else {
                    2 << 16
                },
            ),
        ];
        out.write_all(&self.field_count().to_be_bytes())?;
        let alpha = self
            .samples
            .alpha()
            .then_some((338u16, 3u16, 1u32, 2u32 << 16));
        for (tag, kind, count, value) in fields.into_iter().chain(alpha) {
            out.write_all(&tag.to_be_bytes())?;
            out.write_all(&kind.to_be_bytes())?;
            out.write_all(&count.to_be_bytes())?;
            out.write_all(&value.to_be_bytes())?;
        }
        out.write_all(&next.to_be_bytes())?;
        if self.samples.color() {
            out.write_all(&0x00080008u32.to_be_bytes())?;
            out.write_all(
                &(if self.samples.alpha() {
                    0x00080008u32
                } else {
                    0x00080000u32
                })
                .to_be_bytes(),
            )?;
        }
        for word in [self.size.dpi_x, 1, self.size.dpi_y, 1] {
            out.write_all(&word.to_be_bytes())?;
        }
        if n > 1 {
            let mut offset = data;
            for &length in &self.lengths {
                out.write_all(&offset.to_be_bytes())?;
                offset += length;
            }
            for &length in &self.lengths {
                out.write_all(&length.to_be_bytes())?;
            }
        }
        Ok(())
    }
}

fn suffix(part: usize, split: bool) -> String {
    if split {
        format!("-part-{part:03}")
    } else {
        String::new()
    }
}

// Plan against absolute Classic TIFF offsets, including the header and each
// frame's IFD, strip tables, rational values and aligned compressed bytes.
fn part_end(frames: &[Frame], limit: u32) -> (usize, u32) {
    let mut length = HEADER.len() as u32;
    let mut end = 0;
    for frame in frames {
        let Some(total) = length
            .checked_add(frame.length)
            .filter(|&total| total <= limit)
        else {
            break;
        };
        length = total;
        end += 1;
    }
    (end, length)
}

pub(super) fn combine(
    host: &impl Host,
    options: &ExportOptions,
    frames: &[Frame],
    out: &mut impl Write,
    report: &mut ExportReport,
) -> Result<()> {
    let limit = options.max_part_bytes.unwrap_or(u32::MAX);
    let mut start = 0;
    while start < frames.len() {
        let (count, length) = part_end(&frames[start..], limit);
        let end = start + count;
        if end == start {
            return Err("A single page exceeds the TIFF part limit".into());
        }
        out.write_all(HEADER)?;
        let mut at = HEADER.len() as u32;
        for (i, frame) in frames[start..end].iter().enumerate() {
            let next = at + frame.length;
            frame
                .strips
                .write(out, at, if start + i + 1 == end { 0 } else { next })?;
            let bytes = host.scratch(&frame.name)?.ok_or("Missing TIFF page")?;
            out.write_all(&bytes[frame.start..])?;
            at = next;
            host.progress(
                (frames.len() + start + i + 1) as u32,
                2 * frames.len() as u32,
            )?;
        }
        report.add(
            suffix(report.files.len() + 1, start > 0 || end < frames.len()),
            length as u64,
        );
        start = end;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn recorded_suffixes() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../protocol-fixtures/image-export.json")).unwrap();
    for row in fixture["suffixes"].as_array().unwrap() {
        let count = row.as_array().unwrap().len();
        assert_eq!(
            *row,
            serde_json::json!((1..=count)
                .map(|i| suffix(i, count > 1))
                .collect::<Vec<_>>())
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, io};

    struct Checkpoints(HashMap<String, Vec<u8>>);

    impl Host for Checkpoints {
        fn input_len(&self, _: usize) -> io::Result<u64> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, _: usize, _: u64, _: &mut [u8]) -> io::Result<()> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(self.0.get(name).cloned())
        }
        fn rename(&self, _: &str, _: &str) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn remove(&self, _: &str) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
    }

    fn tiff_pages(bytes: &[u8]) -> Vec<(u16, u16, u16)> {
        let word = |at: usize| u16::from_be_bytes(bytes[at..at + 2].try_into().unwrap());
        let long = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let mut next = long(4) as usize;
        let mut pages = Vec::new();
        while next != 0 {
            let count = word(next) as usize;
            let mut tags = HashMap::new();
            for i in 0..count {
                let at = next + 2 + 12 * i;
                tags.insert(word(at), at);
            }
            let bits_at = tags[&258];
            let bits = if long(bits_at + 4) > 2 {
                word(long(bits_at + 8) as usize)
            } else {
                word(bits_at + 8)
            };
            pages.push((word(tags[&277] + 8), bits, word(tags[&262] + 8)));
            next = long(next + 2 + 12 * count) as usize;
        }
        pages
    }

    #[test]
    fn multi_page_book_is_not_split_at_an_arbitrary_page_count_or_dpi() {
        for source in ["pdf", "djvu"] {
            let options = serde_json::from_value(serde_json::json!({
                "source": source, "format": "multipage-tiff", "desktop": true
            }))
            .unwrap();
            let mut checkpoints = HashMap::new();
            let mut frames = Vec::new();
            for i in 0..26 {
                let size = RasterSize {
                    width: 17,
                    height: 65,
                    dpi_x: 300 + i % 2,
                    dpi_y: 300 + i % 2,
                };
                let name = format!("{i}");
                let bytes = encode(size, &vec![255; 17 * 65 * 4], false).unwrap();
                frames.push(Frame::from_checkpoint(name.clone(), &bytes).unwrap());
                checkpoints.insert(name, bytes);
            }
            let mut output = Vec::new();
            let mut report = ExportReport::default();
            combine(
                &Checkpoints(checkpoints),
                &options,
                &frames,
                &mut output,
                &mut report,
            )
            .unwrap();
            assert_eq!(report.files.len(), 1, "{source}");
            assert_eq!(tiff_pages(&output).len(), 26);
        }
    }

    #[test]
    fn classic_tiff_parts_use_the_full_offset_space() {
        let frame = |payload: u32| {
            let strips = Strips {
                size: RasterSize {
                    width: 17,
                    height: 65,
                    dpi_x: 300,
                    dpi_y: 300,
                },
                lengths: vec![payload - 1, 1],
                samples: Samples::Gray,
            };
            Frame {
                name: String::new(),
                start: 0,
                length: strips.header_len() + payload,
                strips,
            }
        };
        let first = frame(1 << 31);
        let second = frame(u32::MAX - 8 - first.length - first.strips.header_len() - 1);
        let tiny = frame(2);
        assert_eq!(
            part_end(&[first, second, tiny], u32::MAX),
            (2, u32::MAX - 1)
        );
    }

    #[test]
    fn late_pixels_select_exact_tiff_sample_layout() {
        let size = RasterSize {
            width: 17,
            height: 193,
            dpi_x: 300,
            dpi_y: 300,
        };
        let cases = [
            ([0, 0, 0, 255], (1, 1, 1)),
            ([47, 47, 47, 255], (1, 8, 1)),
            ([47, 46, 47, 255], (3, 8, 2)),
            ([47, 47, 47, 73], (2, 8, 1)),
            ([47, 46, 47, 73], (4, 8, 2)),
        ];
        let options = serde_json::from_value(serde_json::json!({
            "source": {"rgba": [size]}, "format": "multipage-tiff", "desktop": true
        }))
        .unwrap();
        for (last, expected) in cases {
            let mut pixels = vec![255; size.width as usize * size.height as usize * 4];
            let end = pixels.len();
            pixels[end - 4..].copy_from_slice(&last);
            let checkpoint = encode(size, &pixels, false).unwrap();
            let frame = Frame::from_checkpoint("page".into(), &checkpoint).unwrap();
            let host = Checkpoints(HashMap::from([("page".into(), checkpoint)]));
            let mut output = Vec::new();
            combine(
                &host,
                &options,
                &[frame],
                &mut output,
                &mut ExportReport::default(),
            )
            .unwrap();
            assert_eq!(tiff_pages(&output), [expected], "{last:?}");
        }
    }
}
