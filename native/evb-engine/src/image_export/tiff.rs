//! Classic TIFF on a forward-only sink. Compress each page once, plan parts
//! from actual strip sizes, then emit IFDs with their final absolute offsets.
use super::{ExportOptions, ExportReport, ExportSource, RasterSize, Result};
use evb_native_support::job::Host;
use evb_raster_io::encode_tiff_rgba_strip_deflate;
use serde::{Deserialize, Serialize};
use std::io::Write;

const HEADER: &[u8] = b"MM\x00*\x00\x00\x00\x08";
const ROWS: u32 = 64;
const FIELDS: u16 = 15;
const DIRECTORY: u32 = 2 + 12 * FIELDS as u32 + 4;

#[derive(Serialize, Deserialize)]
struct Strips {
    size: RasterSize,
    lengths: Vec<u32>,
}

pub(super) struct Frame {
    name: String,
    strips: Strips,
    start: usize,
    length: u32,
}

pub(super) fn encode(size: RasterSize, rgba: &[u8], single: bool) -> Result<Vec<u8>> {
    let row = size.width as usize * 4;
    let mut lengths = Vec::new();
    let mut data = Vec::new();
    for rows in rgba.chunks(row * ROWS as usize) {
        let strip = encode_tiff_rgba_strip_deflate(size.width as usize, rows.len() / row, rows)?;
        lengths.push(strip.len().try_into()?);
        data.extend_from_slice(&strip);
    }
    if data.len() % 2 != 0 {
        data.push(0);
    }
    let strips = Strips { size, lengths };
    let mut bytes = Vec::new();
    if single {
        bytes.extend_from_slice(HEADER);
        strips.write(&mut bytes, HEADER.len() as u32, 0)?;
    } else {
        serde_json::to_writer(&mut bytes, &strips)?;
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(&data);
    Ok(bytes)
}

impl Frame {
    pub(super) fn from_checkpoint(name: String, bytes: &[u8]) -> Result<Self> {
        let end = bytes
            .iter()
            .position(|&b| b == b'\n')
            .ok_or("Incomplete TIFF checkpoint")?;
        let strips: Strips = serde_json::from_slice(&bytes[..end])?;
        let start = end + 1;
        let length = strips.header_len() + u32::try_from(bytes.len() - start)?;
        Ok(Self {
            name,
            strips,
            start,
            length,
        })
    }
}

impl Strips {
    fn header_len(&self) -> u32 {
        // BitsPerSample, two rationals, and (unless inline) the two LONG arrays.
        DIRECTORY
            + 24
            + if self.lengths.len() > 1 {
                self.lengths.len() as u32 * 8
            } else {
                0
            }
    }

    fn write(&self, out: &mut impl Write, at: u32, next: u32) -> Result<()> {
        let n = self.lengths.len() as u32;
        let extra = at + DIRECTORY;
        let data = at + self.header_len();
        let offsets = if n == 1 { data } else { extra + 24 };
        let counts = if n == 1 {
            self.lengths[0]
        } else {
            offsets + 4 * n
        };
        // Entries are sorted by tag. SHORT scalars occupy the high half of
        // the big-endian value word. A one-element LONG is always inline.
        let fields: [(u16, u16, u32, u32); FIELDS as usize] = [
            (256, 4, 1, self.size.width),
            (257, 4, 1, self.size.height),
            (258, 3, 4, extra),
            (259, 3, 1, 8 << 16),
            (262, 3, 1, 2 << 16),
            (273, 4, n, offsets),
            (277, 3, 1, 4 << 16),
            (278, 4, 1, ROWS.min(self.size.height)),
            (279, 4, n, counts),
            (282, 5, 1, extra + 8),
            (283, 5, 1, extra + 16),
            (284, 3, 1, 1 << 16),
            (296, 3, 1, 2 << 16),
            (317, 3, 1, 2 << 16),
            (338, 3, 1, 2 << 16),
        ];
        out.write_all(&FIELDS.to_be_bytes())?;
        for (tag, kind, count, value) in fields {
            out.write_all(&tag.to_be_bytes())?;
            out.write_all(&kind.to_be_bytes())?;
            out.write_all(&count.to_be_bytes())?;
            out.write_all(&value.to_be_bytes())?;
        }
        for word in [
            next,
            0x00080008,
            0x00080008,
            self.size.dpi_x,
            1,
            self.size.dpi_y,
            1,
        ] {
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

pub(super) fn combine(
    host: &impl Host,
    options: &ExportOptions,
    frames: &[Frame],
    out: &mut impl Write,
    report: &mut ExportReport,
) -> Result<()> {
    let djvu = matches!(options.source, ExportSource::Djvu);
    let max_pages = if !options.desktop {
        usize::MAX
    } else if djvu {
        8
    } else {
        25
    };
    let limit = options
        .max_part_bytes
        .unwrap_or(if options.desktop { 1 << 31 } else { u32::MAX });
    let mut start = 0;
    while start < frames.len() {
        let mut end = start;
        let mut length = HEADER.len() as u32;
        for frame in frames[start..].iter().take(max_pages) {
            if options.desktop && djvu && frame.strips.size.dpi_x != frames[start].strips.size.dpi_x
            {
                break;
            }
            let Some(total) = length
                .checked_add(frame.length)
                .filter(|&total| total <= limit)
            else {
                break;
            };
            length = total;
            end += 1;
        }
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
