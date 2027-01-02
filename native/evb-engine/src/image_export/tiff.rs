//! Classic TIFF on a forward-only sink. Compress each page once, plan parts
//! from actual strip sizes, then emit IFDs with their final absolute offsets.
use super::{ExportOptions, ExportReport, RasterSize, Result};
use evb_image_codecs::bilevel::encode_ccitt_g4_unverified;
use evb_native_support::job::Host;
use evb_pdf_tile::{MAX_TILE_HEIGHT, MAX_TILE_PIXELS, MAX_TILE_WIDTH};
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
}

fn pack_binary(width: usize, rows: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let stride = width.div_ceil(8);
    let mut out = vec![0u8; stride * rows];
    let dst = out.chunks_exact_mut(stride);
    for (dst_row, src_row) in dst.zip(rgba.chunks_exact(width * 4)) {
        let mut bad = 0u8;
        for (dst, group) in dst_row.iter_mut().zip(src_row.chunks(32)) {
            let mut byte = 0u8;
            for (i, &[r, g, b, a]) in group.as_chunks::<4>().0.iter().enumerate() {
                bad |= (r ^ g) | (r ^ b) | !a | (r ^ ((r as i8 >> 7) as u8));
                // Canonical bilevel polarity: 1 = black, 0 = white (TIFF WhiteIsZero).
                byte |= (0x80 >> i) & !r;
            }
            *dst = byte;
        }
        if bad != 0 {
            return None;
        }
    }
    Some(out)
}

fn expand_binary(target: Samples, width: usize, rows: usize, bitmap: &[u8], out: &mut Vec<u8>) {
    let (stride, ch) = (width.div_ceil(8), target.channels());
    out.resize(width * rows * ch, 0);
    let dst = out.chunks_exact_mut(width * ch);
    for (row, src) in dst.zip(bitmap.chunks_exact(stride)) {
        for (x, dst) in row.chunks_exact_mut(ch).enumerate() {
            dst.fill(u8::from((src[x >> 3] & (0x80 >> (x & 7))) == 0) * 255);
            if target.alpha() {
                dst[ch - 1] = 255;
            }
        }
    }
}

fn expand_packed(from: Samples, target: Samples, packed: &[u8], out: &mut Vec<u8>) {
    let (sc, dc) = (from.channels(), target.channels());
    out.resize((packed.len() / sc) * dc, 0);
    if from == Samples::Gray && target == Samples::Rgb {
        let (sc, st) = packed.as_chunks::<8>();
        let (dc, dt) = out.as_chunks_mut::<24>();
        for (d, chunk) in dc.iter_mut().zip(sc) {
            let [a, b, c, e, f, g, h, i] = chunk.map(u64::from);
            let w0 = (a * 0x01_0101) | ((b * 0x01_0101) << 24) | ((c * 0x0101) << 48);
            let w1 = c | ((e * 0x01_0101) << 8) | ((f * 0x01_0101) << 32) | (g << 56);
            let w2 = (g * 0x0101) | ((h * 0x01_0101) << 16) | ((i * 0x01_0101) << 40);
            d[..8].copy_from_slice(&w0.to_le_bytes());
            d[8..16].copy_from_slice(&w1.to_le_bytes());
            d[16..].copy_from_slice(&w2.to_le_bytes());
        }
        for (d, &g) in dt.as_chunks_mut::<3>().0.iter_mut().zip(st) {
            *d = [g, g, g];
        }
        return;
    }
    for (d, s) in out.chunks_exact_mut(dc).zip(packed.chunks_exact(sc)) {
        d.fill(s[0]);
        if from.color() {
            d[1..3].copy_from_slice(&s[1..3]);
        }
        d[dc - 1] = if from.alpha() { s[sc - 1] } else { 255 };
    }
}

enum Strip {
    White,
    Binary(Vec<u8>),
    Gray(Vec<u8>),
    Encoded(Samples, Vec<u8>),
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
    strips: Vec<Strip>,
    pending: Vec<u8>,
    scratch: Vec<u8>,
    gray_bytes: usize,
    gray_limit: usize,
}

impl StripEncoder {
    pub(super) fn new(size: RasterSize, single: bool) -> Self {
        let w = size.width.clamp(1, MAX_TILE_WIDTH);
        let h = (MAX_TILE_PIXELS / w).clamp(1, MAX_TILE_HEIGHT);
        // CCITT G4 line widths are 16-bit; wider synthetic rasters fall back to Gray Deflate.
        let bin = size.width <= u32::from(u16::MAX);
        Self {
            size,
            single,
            samples: if bin { Samples::Binary } else { Samples::Gray },
            strips: Vec::new(),
            pending: Vec::new(),
            scratch: Vec::new(),
            gray_bytes: 0,
            gray_limit: w as usize * h.min(size.height.max(1)) as usize * 2,
        }
    }

    fn push_strip(&mut self, rgba: &[u8]) -> Result<()> {
        let (white_chunks, white_tail) = rgba.as_chunks::<16>();
        if white_chunks.iter().all(|&c| c == [255; 16]) && white_tail.iter().all(|&b| b == 255) {
            self.strips.push(Strip::White);
            return Ok(());
        }
        let width = self.size.width as usize;
        let rows = rgba.len() / (width * 4);
        // Keep Binary as 1-bit rows and Gray as raw bytes (bounded by half an RGBA drawing strip)
        // so later widening never round-trips through G4 or Gray Deflate.
        if self.samples == Samples::Binary {
            if let Some(bitmap) = pack_binary(width, rows, rgba) {
                self.strips.push(Strip::Binary(bitmap));
                return Ok(());
            }
            self.samples = Samples::Gray;
        }
        let (pixels, _) = rgba.as_chunks::<4>();
        if self.samples == Samples::Gray {
            let mut diff = 0u32;
            let gray: Vec<u8> = pixels
                .iter()
                .map(|&px| {
                    let p = u32::from_le_bytes(px);
                    diff |= ((p ^ (p >> 8)) & 0x0000_FFFF) | (!p & 0xFF00_0000);
                    p as u8
                })
                .collect();
            if diff == 0 {
                self.gray_bytes += gray.len();
                self.strips.push(Strip::Gray(gray));
                for strip in &mut self.strips {
                    if self.gray_bytes <= self.gray_limit {
                        break;
                    }
                    if let Strip::Gray(raw) = strip {
                        let b = encode_tiff_strip_deflate(width, raw.len() / width, 1, false, raw)?;
                        self.gray_bytes -= raw.len();
                        *strip = Strip::Encoded(Samples::Gray, b);
                    }
                }
                return Ok(());
            }
            self.samples = match ((diff & 0xFFFF) != 0, (diff >> 24) != 0) {
                (true, true) => Samples::Rgba,
                (true, false) => Samples::Rgb,
                _ => Samples::GrayAlpha,
            };
        }
        if self.samples == Samples::Rgb {
            let mut alpha = 0u8;
            self.scratch.resize(pixels.len() * 3, 0);
            for (d, &[r, g, b, a]) in self.scratch.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
                *d = [r, g, b];
                alpha |= !a;
            }
            if alpha != 0 {
                self.samples = Samples::Rgba;
            }
        } else if self.samples == Samples::GrayAlpha {
            let mut color = 0u8;
            self.scratch.clear();
            self.scratch.extend(pixels.iter().flat_map(|&[r, g, b, a]| {
                color |= (r ^ g) | (r ^ b);
                [r, a]
            }));
            if color != 0 {
                self.samples = Samples::Rgba;
            }
        }
        let ch = self.samples.channels();
        let packed = if ch == 4 { rgba } else { &self.scratch };
        let bytes = encode_tiff_strip_deflate(width, rows, ch, false, packed)?;
        self.strips.push(Strip::Encoded(self.samples, bytes));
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

    fn encode_strip(&mut self, strip: Strip, rows: usize) -> Result<Vec<u8>> {
        let (w, ch) = (self.size.width as usize, self.samples.channels());
        let bin = self.samples == Samples::Binary;
        let deflate = |raw: &[u8]| Ok(encode_tiff_strip_deflate(w, rows, ch, false, raw)?);
        let g4 = |b: &[u8]| encode_ccitt_g4_unverified(b, self.size.width, rows.try_into()?);
        match strip {
            Strip::Encoded(from, b) if from == self.samples => return Ok(b),
            Strip::Gray(g) if self.samples == Samples::Gray => return deflate(&g),
            Strip::Binary(b) if bin => return g4(&b),
            Strip::White if bin => return g4(&vec![0; w.div_ceil(8) * rows]),
            Strip::White => return deflate(&vec![255; w * ch * rows]),
            Strip::Binary(b) => expand_binary(self.samples, w, rows, &b, &mut self.scratch),
            Strip::Gray(g) => expand_packed(Samples::Gray, self.samples, &g, &mut self.scratch),
            Strip::Encoded(from, b) => {
                let sc = from.channels();
                let packed = inflate_tiff_strip(&b, w * sc, rows, sc, false)?;
                expand_packed(from, self.samples, &packed, &mut self.scratch);
            }
        }
        deflate(&self.scratch)
    }

    pub(super) fn finish(mut self) -> Result<Vec<u8>> {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            self.push_strip(&pending)?;
        }
        let mut lengths = Vec::with_capacity(self.strips.len());
        let mut data = Vec::new();
        let mut white: Option<Vec<u8>> = None;
        for (index, strip) in std::mem::take(&mut self.strips).into_iter().enumerate() {
            let rows = ROWS.min(self.size.height - index as u32 * ROWS) as usize;
            let encoded;
            let bytes = match strip {
                Strip::White if rows == ROWS as usize => match &white {
                    Some(b) => b.as_slice(),
                    None => white.insert(self.encode_strip(Strip::White, rows)?),
                },
                strip => {
                    encoded = self.encode_strip(strip, rows)?;
                    &encoded
                }
            };
            lengths.push(bytes.len().try_into()?);
            data.extend_from_slice(bytes);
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
        13 + u16::from(self.samples != Samples::Binary) + u16::from(self.samples.alpha())
    }

    fn directory_len(&self) -> u32 {
        2 + 12 * u32::from(self.field_count()) + 4
    }

    fn header_len(&self) -> u32 {
        let n = self.lengths.len() as u32;
        self.directory_len() + u32::from(self.samples.color()) * 8 + 16 + u32::from(n > 1) * n * 8
    }

    fn write(&self, out: &mut impl Write, at: u32, next: u32) -> Result<()> {
        let n = self.lengths.len() as u32;
        let extra = at + self.directory_len();
        let rationals = extra + u32::from(self.samples.color()) * 8;
        let data = at + self.header_len();
        let (c0, offsets) = (self.lengths[0], if n == 1 { data } else { rationals + 16 });
        let counts = if n == 1 { c0 } else { offsets + 4 * n };
        let bin = self.samples == Samples::Binary;
        let channels = self.samples.channels() as u32;
        let bits = match self.samples {
            Samples::Binary => 1 << 16,
            Samples::Gray => 8 << 16,
            Samples::GrayAlpha => 0x00080008,
            _ => extra,
        };
        let photometric = match self.samples {
            Samples::Binary => 0,
            Samples::Gray | Samples::GrayAlpha => 1 << 16,
            Samples::Rgb | Samples::Rgba => 2 << 16,
        };
        let fields: [(u16, u16, u32, u32); 13] = [
            (256, 4, 1, self.size.width),
            (257, 4, 1, self.size.height),
            (258, 3, channels, bits),
            (259, 3, 1, if bin { 4 << 16 } else { 8 << 16 }),
            (262, 3, 1, photometric),
            (273, 4, n, offsets),
            (277, 3, 1, channels << 16),
            (278, 4, 1, ROWS.min(self.size.height)),
            (279, 4, n, counts),
            (282, 5, 1, rationals),
            (283, 5, 1, rationals + 8),
            (284, 3, 1, 1 << 16),
            (296, 3, 1, 2 << 16),
        ];
        out.write_all(&self.field_count().to_be_bytes())?;
        let predictor = (!bin).then_some((317, 3, 1, 2 << 16));
        let alpha = self.samples.alpha().then_some((338, 3, 1, 2 << 16));
        for (tag, kind, count, value) in fields.into_iter().chain(predictor).chain(alpha) {
            out.write_all(&tag.to_be_bytes())?;
            out.write_all(&kind.to_be_bytes())?;
            out.write_all(&count.to_be_bytes())?;
            out.write_all(&value.to_be_bytes())?;
        }
        out.write_all(&next.to_be_bytes())?;
        if self.samples.color() {
            let tail = 0x00080000u32 | (u32::from(self.samples.alpha()) * 8);
            out.write_all(&0x00080008u32.to_be_bytes())?;
            out.write_all(&tail.to_be_bytes())?;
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
    let (mut length, mut end) = (HEADER.len() as u32, 0);
    for frame in frames {
        let Some(total) = length.checked_add(frame.length).filter(|&t| t <= limit) else {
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
    let (limit, n, mut start) = (options.max_part_bytes.unwrap_or(u32::MAX), frames.len(), 0);
    while start < n {
        let (count, length) = part_end(&frames[start..], limit);
        let end = start + count;
        if end == start {
            return Err("A single page exceeds the TIFF part limit".into());
        }
        out.write_all(HEADER)?;
        let mut at = HEADER.len() as u32;
        for (i, frame) in frames[start..end].iter().enumerate() {
            let next = at + frame.length;
            let link = if start + i + 1 == end { 0 } else { next };
            frame.strips.write(out, at, link)?;
            let bytes = host.scratch(&frame.name)?.ok_or("Missing TIFF page")?;
            out.write_all(&bytes[frame.start..])?;
            at = next;
            host.progress((n + start + i + 1) as u32, 2 * n as u32)?;
        }
        let split = start > 0 || end < n;
        report.add(suffix(report.files.len() + 1, split), length as u64);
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

    fn tiff_pages(bytes: &[u8]) -> Vec<(u16, u16, u16, u16, Option<u16>)> {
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
            pages.push((
                word(tags[&277] + 8),
                bits,
                word(tags[&259] + 8),
                word(tags[&262] + 8),
                tags.get(&317).map(|&at| word(at + 8)),
            ));
            next = long(next + 2 + 12 * count) as usize;
        }
        pages
    }

    fn tiff_strips(bytes: &[u8]) -> Vec<&[u8]> {
        let word = |at: usize| u16::from_be_bytes(bytes[at..at + 2].try_into().unwrap());
        let long = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let dir = long(4) as usize;
        let count = word(dir) as usize;
        let mut tags = HashMap::new();
        for i in 0..count {
            let at = dir + 2 + 12 * i;
            tags.insert(word(at), at);
        }
        let n = long(tags[&273] + 4) as usize;
        if n == 1 {
            let off = long(tags[&273] + 8) as usize;
            let len = long(tags[&279] + 8) as usize;
            return vec![&bytes[off..off + len]];
        }
        let offs_at = long(tags[&273] + 8) as usize;
        let lens_at = long(tags[&279] + 8) as usize;
        (0..n)
            .map(|i| {
                let off = long(offs_at + 4 * i) as usize;
                let len = long(lens_at + 4 * i) as usize;
                &bytes[off..off + len]
            })
            .collect()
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
            ([0, 0, 0, 255], (1, 1, 4, 0, None)),
            ([47, 47, 47, 255], (1, 8, 8, 1, Some(2))),
            ([47, 46, 47, 255], (3, 8, 8, 2, Some(2))),
            ([47, 47, 47, 73], (2, 8, 8, 1, Some(2))),
            ([47, 46, 47, 73], (4, 8, 8, 2, Some(2))),
        ];
        let options = serde_json::from_value(serde_json::json!({
            "source": {"rgba": [size]}, "format": "multipage-tiff", "desktop": true
        }))
        .unwrap();
        for (last, expected) in cases {
            let mut pixels = vec![255; size.width as usize * size.height as usize * 4];
            let end = pixels.len();
            pixels[end - 4..].copy_from_slice(&last);
            let single = encode(size, &pixels, true).unwrap();
            assert_eq!(tiff_pages(&single), [expected], "single {last:?}");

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
            assert_eq!(tiff_pages(&output), [expected], "multi {last:?}");
        }
    }

    #[test]
    fn bilevel_g4_tiff_round_trips_and_widens_losslessly() {
        let size = RasterSize {
            width: 37,
            height: 145,
            dpi_x: 300,
            dpi_y: 300,
        };
        let width = size.width as usize;
        let height = size.height as usize;
        let mut bw = vec![255u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let black = (x == 0 && y == 0)
                    || (x == width - 1 && y == height - 1)
                    || ((x / 3 + y / 5) % 2 == 0 && (x + y) % 7 != 0);
                if black {
                    let i = (y * width + x) * 4;
                    bw[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }

        // Pure black-and-white page encodes as 1-bit CCITT Group 4 (WhiteIsZero) and decodes bit-for-bit.
        let tiff = encode(size, &bw, true).unwrap();
        assert_eq!(tiff_pages(&tiff), [(1, 1, 4, 0, None)]);
        let strips = tiff_strips(&tiff);
        assert_eq!(strips.len(), height.div_ceil(ROWS as usize));
        let stride = width.div_ceil(8);
        let mut decoded = Vec::with_capacity(bw.len());
        for (idx, strip) in strips.iter().enumerate() {
            let rows = (ROWS as usize).min(height - idx * ROWS as usize);
            let mut bitmap = vec![0u8; stride * rows];
            evb_image_codecs::ccitt::decode_g4_rows_slice(strip, size.width, stride, &mut bitmap)
                .unwrap();
            for row in bitmap.chunks_exact(stride) {
                for x in 0..width {
                    let gray = if ((row[x / 8] >> (7 - x % 8)) & 1) != 0 {
                        0
                    } else {
                        255
                    };
                    decoded.extend_from_slice(&[gray, gray, gray, 255]);
                }
            }
        }
        assert_eq!(decoded, bw);

        // Late gray or color pixel in strip 2 widens earlier G4 strips losslessly to Deflate.
        for (late, expected_channels, expected_layout) in [
            ([120, 120, 120, 255], 1usize, (1, 8, 8, 1, Some(2))),
            ([10, 200, 30, 255], 3usize, (3, 8, 8, 2, Some(2))),
        ] {
            let mut mixed = bw.clone();
            let last = mixed.len() - 4;
            mixed[last..].copy_from_slice(&late);
            let widened = encode(size, &mixed, true).unwrap();
            assert_eq!(tiff_pages(&widened), [expected_layout]);
            let strips = tiff_strips(&widened);
            let mut decoded = Vec::with_capacity(mixed.len());
            for (idx, strip) in strips.iter().enumerate() {
                let rows = (ROWS as usize).min(height - idx * ROWS as usize);
                let inflated = inflate_tiff_strip(
                    strip,
                    width * expected_channels,
                    rows,
                    expected_channels,
                    false,
                )
                .unwrap();
                for pixel in inflated.chunks_exact(expected_channels) {
                    if expected_channels == 1 {
                        decoded.extend_from_slice(&[pixel[0], pixel[0], pixel[0], 255]);
                    } else {
                        decoded.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                    }
                }
            }
            assert_eq!(decoded, mixed, "widened {late:?}");
        }
    }

    #[test]
    fn white_cache_and_packed_widening_round_trip_losslessly() {
        let size = RasterSize {
            width: 19,
            height: 205, // 3 full 64-row strips + 13-row tail
            dpi_x: 300,
            dpi_y: 300,
        };
        let (w, h) = (size.width as usize, size.height as usize);
        let strip_len = w * ROWS as usize * 4;
        // Strip 0: white, strip 1: first_px, strip 2: white (hits cache), strip 3: late_px + tail
        for (first, late, ch, expected) in [
            (
                [90, 90, 90, 255],
                [10, 200, 30, 255],
                3,
                (3, 8, 8, 2, Some(2)),
            ),
            (
                [90, 90, 90, 255],
                [90, 90, 90, 120],
                2,
                (2, 8, 8, 1, Some(2)),
            ),
            (
                [90, 90, 90, 255],
                [10, 200, 30, 120],
                4,
                (4, 8, 8, 2, Some(2)),
            ),
            (
                [90, 90, 90, 120],
                [10, 200, 30, 255],
                4,
                (4, 8, 8, 2, Some(2)),
            ),
            (
                [10, 200, 30, 255],
                [90, 90, 90, 120],
                4,
                (4, 8, 8, 2, Some(2)),
            ),
        ] {
            let mut rgba = vec![255u8; w * h * 4];
            rgba[strip_len..strip_len + 4].copy_from_slice(&first);
            rgba[3 * strip_len..3 * strip_len + 4].copy_from_slice(&late);
            let tiff = encode(size, &rgba, true).unwrap();
            assert_eq!(tiff_pages(&tiff), [expected]);
            let mut decoded = Vec::with_capacity(rgba.len());
            for (idx, strip) in tiff_strips(&tiff).iter().enumerate() {
                let rows = (ROWS as usize).min(h - idx * ROWS as usize);
                let inflated = inflate_tiff_strip(strip, w * ch, rows, ch, false).unwrap();
                for px in inflated.chunks_exact(ch) {
                    decoded.extend_from_slice(&match ch {
                        2 => [px[0], px[0], px[0], px[1]],
                        3 => [px[0], px[1], px[2], 255],
                        4 => [px[0], px[1], px[2], px[3]],
                        _ => unreachable!(),
                    });
                }
            }
            assert_eq!(decoded, rgba, "{first:?}->{late:?}");
        }
    }

    #[test]
    fn late_colour_matches_through_raw_and_flushed_gray_paths() {
        let a4_300 = RasterSize {
            width: 2481,
            height: 3508,
            dpi_x: 300,
            dpi_y: 300,
        };
        assert!(
            StripEncoder::new(a4_300, true).gray_limit
                >= a4_300.width as usize * a4_300.height as usize
        );

        let size = RasterSize {
            width: 23,
            height: 260, // 4 full 64-row strips + 4-row tail
            dpi_x: 300,
            dpi_y: 300,
        };
        let (w, h) = (size.width as usize, size.height as usize);
        let strip_len = w * ROWS as usize * 4;
        let mut rgba = vec![255u8; w * h * 4];
        // Strips 0..3: distinct gray patterns (every strip is non-white Gray).
        for strip in 0..4 {
            let start = strip * strip_len;
            let (pixels, _) = rgba[start..start + strip_len].as_chunks_mut::<4>();
            for (i, px) in pixels.iter_mut().enumerate() {
                let g = ((i + strip * 37) % 250 + 3) as u8;
                *px = [g, g, g, 255];
            }
        }
        // Last strip (strip 4): colour pixel forces Gray -> Rgb widening.
        rgba[4 * strip_len..4 * strip_len + 4].copy_from_slice(&[20, 140, 210, 255]);

        let mut raw = StripEncoder::new(size, true);
        raw.push_rgba_rows(&rgba).unwrap();
        assert!(raw.strips[..4].iter().all(|s| matches!(s, Strip::Gray(_))));
        let raw_tiff = raw.finish().unwrap();

        let mut flushed = StripEncoder::new(size, true);
        flushed.gray_limit = w * ROWS as usize; // flushes oldest Gray strips before strip 4
        flushed.push_rgba_rows(&rgba).unwrap();
        assert!(matches!(
            flushed.strips[0],
            Strip::Encoded(Samples::Gray, _)
        ));
        assert!(matches!(flushed.strips[3], Strip::Gray(_)));
        let flushed_tiff = flushed.finish().unwrap();

        let mut flushed_all = StripEncoder::new(size, true);
        flushed_all.gray_limit = 0; // flushes every Gray strip immediately
        flushed_all.push_rgba_rows(&rgba).unwrap();
        assert!(flushed_all.strips[..4]
            .iter()
            .all(|s| matches!(s, Strip::Encoded(Samples::Gray, _))));
        let flushed_all_tiff = flushed_all.finish().unwrap();

        assert_eq!(raw_tiff, flushed_tiff);
        assert_eq!(raw_tiff, flushed_all_tiff);
        assert_eq!(tiff_pages(&raw_tiff), [(3, 8, 8, 2, Some(2))]);
    }
}
