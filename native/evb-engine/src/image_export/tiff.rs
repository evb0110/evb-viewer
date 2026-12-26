//! Classic TIFF on a forward-only sink. Compress each page once, plan parts
//! from actual strip sizes, then emit IFDs with their final absolute offsets.
use super::{ExportOptions, ExportReport, RasterSize, Result};
use evb_image_codecs::bilevel::G4RowEncoder;
use evb_native_support::{
    batch::{run_ordered_batch, BatchOutput, BatchStep},
    job::Host,
};
use evb_raster_io::{encode_tiff_raw_strip_deflate, encode_tiff_strip_deflate, inflate_tiff_strip};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, io::Write};

const HEADER: &[u8] = b"MM\x00*\x00\x00\x00\x08";
pub(super) const ROWS: u32 = 64;
const DEFLATE: u16 = 8;
const GROUP4: u16 = 4;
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

/// Group 4 for one strip of packed one-is-white rows.
fn encode_g4_strip(width: u32, rows: &[u8], row_bytes: usize) -> Result<Vec<u8>> {
    let mut encoder = G4RowEncoder::new(Vec::new(), width, (rows.len() / row_bytes).try_into()?)?;
    let mut black = Vec::with_capacity(row_bytes);
    for row in rows.chunks_exact(row_bytes) {
        black.clear();
        black.extend(row.iter().map(|byte| !byte));
        if !width.is_multiple_of(8) {
            black[row_bytes - 1] &= 0xff << (8 - width % 8);
        }
        encoder.write_row(&black)?;
    }
    encoder.finish()
}

/// Black and white frames are Group 4. A width above the codec's limit and a
/// dither that Group 4 would grow past its raw bits stay 1-bit Deflate.
fn g4_fits(width: u32) -> bool {
    u16::try_from(width).is_ok()
}

#[derive(Serialize, Deserialize)]
struct Strips {
    size: RasterSize,
    lengths: Vec<u32>,
    #[serde(default)]
    samples: Samples,
    // Existing ordinary checkpoints serialize exactly as before. Exact scan
    // frames carry native rational DPI and bounded rows-per-strip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    density: Option<[[u32; 2]; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rows_per_strip: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bits_per_component: Option<u8>,
    // Absent in Deflate frames, which is what every older checkpoint holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compression: Option<u16>,
}

/// One compressed strip and the sample layout it holds.
type EncodedStrip = (Samples, Vec<u8>);

pub(super) struct StripEncoder {
    size: RasterSize,
    density: Option<[[u32; 2]; 2]>,
    single: bool,
    samples: Samples,
    strips: Vec<EncodedStrip>,
    pending: Vec<u8>,
}

impl StripEncoder {
    pub(super) fn new(size: RasterSize, density: Option<[[u32; 2]; 2]>, single: bool) -> Self {
        Self {
            size,
            density,
            single,
            samples: Samples::Binary,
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
        let (strips, compression) = match self.group4()? {
            Some(strips) => (strips, Some(GROUP4)),
            None => (self.strips, None),
        };
        for (index, (samples, strip)) in strips.into_iter().enumerate() {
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
            density: self.density,
            rows_per_strip: None,
            bits_per_component: None,
            compression,
        };
        let mut bytes = strips.frame_header(self.single)?;
        bytes.extend_from_slice(&data);
        Ok(bytes)
    }

    /// The finished page as Group 4 strips, once no later row needs gray.
    fn group4(&self) -> Result<Option<Vec<EncodedStrip>>> {
        if self.samples != Samples::Binary || !g4_fits(self.size.width) {
            return Ok(None);
        }
        let row_bytes = Samples::Binary.row_bytes(self.size.width as usize);
        let Some((limit, _)) = exact_tiff_output_bounds(row_bytes as u64, self.size.height) else {
            return Ok(None);
        };
        let mut total = 0;
        let mut strips = Vec::with_capacity(self.strips.len());
        for (index, (_, strip)) in self.strips.iter().enumerate() {
            let rows = ROWS.min(self.size.height - index as u32 * ROWS) as usize;
            let packed = inflate_tiff_strip(strip, row_bytes, rows, 1, true)?;
            let strip = encode_g4_strip(self.size.width, &packed, row_bytes)?;
            total += strip.len() as u64;
            if total > limit {
                return Ok(None);
            }
            strips.push((Samples::Binary, strip));
        }
        Ok(Some(strips))
    }
}

pub(super) struct Frame {
    name: String,
    start: usize,
    length: u32,
}

pub(super) fn encode(size: RasterSize, rgba: &[u8], single: bool) -> Result<Vec<u8>> {
    let mut encoder = StripEncoder::new(size, None, single);
    encoder.push_rgba_rows(rgba)?;
    encoder.finish()
}

/// A TIFF Resolution is an unsigned numerator/denominator pair. Select
/// the first round-trip-equivalent continued fraction, or the closest
/// bounded convergent/semiconvergent when the exact ratio cannot be stored.
pub(super) fn rational_dpi(dpi: f64) -> Result<[u32; 2]> {
    let limit = u64::from(u32::MAX);
    if !(1.0 / limit as f64..=limit as f64).contains(&dpi) {
        return Err("Exact scan resolution cannot be represented in TIFF".into());
    }
    let (mut p0, mut q0, mut p1, mut q1) = (0u64, 1u64, 1u64, 0u64);
    let mut remainder = dpi;
    loop {
        let p_cap = (limit - p0).checked_div(p1).unwrap_or(limit);
        let q_cap = (limit - q0).checked_div(q1).unwrap_or(limit);
        let cap = p_cap.min(q_cap);
        let integer = remainder.floor();
        if integer > cap as f64 {
            let (p2, q2) = (p0 + cap * p1, q0 + cap * q1);
            let error = |p: u64, q: u64| {
                if p == 0 || q == 0 {
                    f64::INFINITY
                } else {
                    (p as f64 / q as f64 - dpi).abs()
                }
            };
            let (p, q) = if error(p1, q1) <= error(p2, q2) {
                (p1, q1)
            } else {
                (p2, q2)
            };
            return Ok([u32::try_from(p)?, u32::try_from(q)?]);
        }
        let a = integer as u64;
        let (p, q) = (p0 + a * p1, q0 + a * q1);
        if p != 0 && q != 0 && (p as f64 / q as f64 - dpi).abs() <= f64::EPSILON * dpi * 2.0 {
            return Ok([u32::try_from(p)?, u32::try_from(q)?]);
        }
        let fraction = remainder - integer;
        if fraction == 0.0 {
            return Ok([u32::try_from(p)?, u32::try_from(q)?]);
        }
        (p0, q0, p1, q1) = (p1, q1, p, q);
        remainder = 1.0 / fraction;
    }
}

/// Maximum compressed payload and standalone/checkpoint header allocation.
/// Each independently deflated strip has its own framing and rounding.
pub(super) fn exact_tiff_output_bounds(row_bytes: u64, height: u32) -> Option<(u64, u64)> {
    if row_bytes == 0 || row_bytes > 1024 * 1024 || height == 0 {
        return None;
    }
    let rows = (1024 * 1024 / row_bytes).clamp(1, u64::from(ROWS));
    let strips = u64::from(height).div_ceil(rows);
    let raw = row_bytes.checked_mul(u64::from(height))?;
    let payload = raw
        .checked_add(raw.div_ceil(16384).checked_mul(5)?)?
        .checked_add(strips.checked_mul(128)?)?;
    let header = 1024u64.checked_add(strips.checked_mul(16)?)?;
    Some((payload, header))
}

pub(super) fn exact_tiff_writer_peak(row_bytes: u64, height: u32) -> Option<u64> {
    let (payload, header) = exact_tiff_output_bounds(row_bytes, height)?;
    let raw = row_bytes.checked_mul(u64::from(height))?;
    let rows = (1024 * 1024 / row_bytes).clamp(1, u64::from(ROWS));
    let strips = u64::from(height).div_ceil(rows);
    raw.checked_add(payload)?
        .checked_add(header.checked_mul(3)?)?
        .checked_add(strips.checked_mul(4)?)?
        .checked_add(4 * 1024 * 1024)
}

pub(super) fn encode_exact(
    scan: &evb_pdf_page_ops::ExactScanRaster,
    mut source: Option<&mut evb_pdf_page_ops::ExactScanRows<'_>>,
    row_bytes: usize,
    single: bool,
    (workers, budget): (usize, u64),
    mut cancel: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    let samples = match (scan.bits_per_component, scan.components) {
        (1, 1) => Samples::Binary,
        (2 | 4 | 8 | 16, 1) => Samples::Gray,
        (8 | 16, 3) => Samples::Rgb,
        _ => return Err("Unsupported exact TIFF sample layout".into()),
    };
    let density = Some([rational_dpi(scan.dpi_x)?, rational_dpi(scan.dpi_y)?]);
    let rows = (1024 * 1024 / row_bytes).clamp(1, ROWS as usize);
    let (payload_bound, header_bound) =
        exact_tiff_output_bounds(u64::try_from(row_bytes)?, scan.height)
            .ok_or("Exact TIFF output limits exceeded")?;
    let allocation = usize::try_from(
        payload_bound
            .checked_add(header_bound)
            .ok_or("Exact TIFF output allocation overflow")?,
    )?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(allocation)?;
    let mut lengths = Vec::new();
    lengths.try_reserve_exact((scan.height as usize).div_ceil(rows))?;
    let mut group4 = samples == Samples::Binary && g4_fits(scan.width);
    // Strips are independent. The page's own peak already holds one of them; more run at once only
    // in what the budget leaves. A strip needs its compressed copy twice and the encoder's state.
    let peak = exact_tiff_writer_peak(u64::try_from(row_bytes)?, scan.height).unwrap_or(budget);
    // A scan that comes row by row is not held.
    let held = match source {
        Some(_) => row_bytes as u64 * u64::from(scan.height),
        None => 0,
    };
    let spare = budget.saturating_sub(peak.saturating_sub(held));
    let encode_strip = |chunk: &[u8], group4: bool| -> Result<Vec<u8>> {
        let rows = chunk.len() / row_bytes;
        if group4 {
            return encode_g4_strip(scan.width, chunk, row_bytes);
        }
        Ok(if matches!(scan.bits_per_component, 1 | 8) {
            encode_tiff_strip_deflate(
                scan.width as usize,
                rows,
                samples.channels(),
                samples == Samples::Binary,
                chunk,
            )?
        } else {
            encode_tiff_raw_strip_deflate(row_bytes, rows, chunk)?
        })
    };
    loop {
        let mut too_long = false;
        let encoded = run_ordered_batch(
            super::exact_scan_chunks(scan, source.as_deref_mut(), row_bytes, rows),
            workers,
            spare,
            |chunk| -> Result<BatchStep<Cow<'_, [u8]>, Vec<u8>>> {
                cancel()?;
                let chunk = chunk?;
                Ok(BatchStep::Work {
                    weight: 3 * chunk.len() as u64 + 512 * 1024,
                    input: chunk,
                })
            },
            |chunk, _| encode_strip(&chunk, group4).map_err(super::sendable),
            |strip| {
                let (BatchOutput::Worked(strip) | BatchOutput::Ready(strip)) = strip;
                too_long = (bytes.len() + strip.len()) as u64 > payload_bound;
                if too_long {
                    return Err("Exact TIFF payload exceeds admitted bound".into());
                }
                lengths.push(u32::try_from(strip.len())?);
                bytes.extend_from_slice(&strip);
                Ok(())
            },
        );
        match encoded {
            Ok(()) => break,
            Err(_) if too_long && group4 => {
                group4 = false;
                bytes.clear();
                lengths.clear();
            }
            Err(error) => return Err(error),
        }
    }
    // RasterSize remains the legacy integer protocol shape. TIFF serialization
    // uses the exact density above; old checkpoint readers never see new names.
    let size = RasterSize {
        width: scan.width,
        height: scan.height,
        dpi_x: scan.dpi_x.round().max(1.0) as u32,
        dpi_y: scan.dpi_y.round().max(1.0) as u32,
    };
    let strips = Strips {
        size,
        lengths,
        samples,
        density,
        rows_per_strip: Some(rows as u32),
        bits_per_component: Some(scan.bits_per_component),
        compression: group4.then_some(GROUP4),
    };
    let total = bytes.len();
    let padding = total % 2;
    let header = strips.frame_header(single)?;
    let extra = header
        .len()
        .checked_add(padding)
        .ok_or("Exact TIFF header length overflow")?;
    let end = total
        .checked_add(extra)
        .ok_or("Exact TIFF payload length overflow")?;
    cancel()?;
    if u64::try_from(extra)? > header_bound || end > allocation {
        return Err("Exact TIFF header exceeds admitted bound".into());
    }
    bytes.resize(end, 0);
    // Only the small header is separate; move the compressed stream in place.
    bytes.copy_within(..total, header.len());
    bytes[..header.len()].copy_from_slice(&header);
    cancel()?;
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
        let length = strips
            .header_len()
            .checked_add(u32::try_from(bytes.len() - start)?)
            .ok_or("A single page exceeds the TIFF offset limit")?;
        Ok(Self {
            name,
            start,
            length,
        })
    }
}

impl Strips {
    fn frame_header(&self, single: bool) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if single {
            bytes.extend_from_slice(HEADER);
            self.write(&mut bytes, HEADER.len() as u32, 0)?;
        } else {
            serde_json::to_writer(&mut bytes, self)?;
            bytes.push(b'\n');
        }
        Ok(bytes)
    }

    fn group4(&self) -> bool {
        self.compression == Some(GROUP4)
    }

    fn field_count(&self) -> u16 {
        // Predictor belongs to Deflate only.
        13 + u16::from(!self.group4()) + u16::from(self.samples.alpha())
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
        let bpc = u32::from(self.bits_per_component.unwrap_or(
            if self.samples == Samples::Binary {
                1
            } else {
                8
            },
        ));
        let bits = match self.samples {
            Samples::Binary | Samples::Gray => bpc << 16,
            Samples::GrayAlpha => (bpc << 16) | bpc,
            _ => extra,
        };
        let fields: [(u16, u16, u32, u32); 13] = [
            (256, 4, 1, self.size.width),
            (257, 4, 1, self.size.height),
            (258, 3, channels, bits),
            (
                259,
                3,
                1,
                u32::from(self.compression.unwrap_or(DEFLATE)) << 16,
            ),
            (
                262,
                3,
                1,
                if self.samples.color() {
                    2 << 16
                } else if self.group4() {
                    0 // White is zero, as fax readers expect.
                } else {
                    1 << 16
                },
            ),
            (273, 4, n, offsets),
            (277, 3, 1, channels << 16),
            (
                278,
                4,
                1,
                self.rows_per_strip.unwrap_or(ROWS).min(self.size.height),
            ),
            (279, 4, n, counts),
            (282, 5, 1, rationals),
            (283, 5, 1, rationals + 8),
            (284, 3, 1, 1 << 16),
            (296, 3, 1, 2 << 16),
        ];
        let predictor = (!self.group4()).then_some((
            317u16,
            3u16,
            1u32,
            if bpc == 8 { 2u32 << 16 } else { 1 << 16 },
        ));
        out.write_all(&self.field_count().to_be_bytes())?;
        let alpha = self
            .samples
            .alpha()
            .then_some((338u16, 3u16, 1u32, 2u32 << 16));
        for (tag, kind, count, value) in fields.into_iter().chain(predictor).chain(alpha) {
            out.write_all(&tag.to_be_bytes())?;
            out.write_all(&kind.to_be_bytes())?;
            out.write_all(&count.to_be_bytes())?;
            out.write_all(&value.to_be_bytes())?;
        }
        out.write_all(&next.to_be_bytes())?;
        if self.samples.color() {
            let pair = (bpc << 16) | bpc;
            out.write_all(&pair.to_be_bytes())?;
            out.write_all(
                &(if self.samples.alpha() {
                    pair
                } else {
                    bpc << 16
                })
                .to_be_bytes(),
            )?;
        }
        for word in self
            .density
            .unwrap_or([[self.size.dpi_x, 1], [self.size.dpi_y, 1]])
            .into_iter()
            .flatten()
        {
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
            // Keep only the frame offset plan across the book. Strip tables
            // are read one frame at a time with the already-checkpointed payload.
            let bytes = host.scratch(&frame.name)?.ok_or("Missing TIFF page")?;
            let header = bytes
                .get(..frame.start)
                .ok_or("Incomplete TIFF checkpoint")?;
            let strips: Strips = serde_json::from_slice(header)?;
            if strips
                .header_len()
                .checked_add(u32::try_from(bytes.len() - frame.start)?)
                != Some(frame.length)
            {
                return Err("TIFF checkpoint size changed".into());
            }
            strips.write(out, at, if start + i + 1 == end { 0 } else { next })?;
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
pub(super) mod tests {
    use super::*;
    use std::{collections::HashMap, io};

    /// One directory of a written file with its samples, one-is-white.
    #[derive(Debug)]
    pub(in crate::image_export) struct Page {
        pub width: u32,
        pub height: u32,
        pub compression: u16,
        pub photometric: u16,
        pub channels: u16,
        pub bits: u16,
        pub dpi: [f64; 2],
        pub samples: Vec<u8>,
    }

    /// Reads every directory by its own tags, so a wrong tag shows as wrong
    /// samples and not only as a wrong tag.
    pub(in crate::image_export) fn read_pages(bytes: &[u8]) -> Vec<Page> {
        assert_eq!(&bytes[..4], b"MM\0*");
        let word = |at: usize| u16::from_be_bytes(bytes[at..at + 2].try_into().unwrap());
        let long = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let mut next = long(4) as usize;
        let mut pages = Vec::new();
        while next != 0 {
            let count = word(next) as usize;
            let tags: HashMap<u16, usize> = (0..count)
                .map(|i| next + 2 + 12 * i)
                .map(|at| (word(at), at))
                .collect();
            let value = |tag: u16| long(tags[&tag] + 8);
            let short = |tag: u16| word(tags[&tag] + 8);
            let (width, height) = (value(256), value(257));
            let (compression, photometric, channels) = (short(259), short(262), short(277));
            assert_eq!((short(284), short(296)), (1, 2));
            let bits_at = tags[&258];
            assert_eq!(long(bits_at + 4), u32::from(channels));
            let bits_at = if channels > 2 {
                long(bits_at + 8) as usize
            } else {
                bits_at + 8
            };
            let bits = word(bits_at);
            assert!((0..usize::from(channels)).all(|i| word(bits_at + 2 * i) == bits));
            assert_eq!(tags.contains_key(&338), matches!(channels, 2 | 4));
            assert_eq!(
                photometric,
                match (channels >= 3, compression) {
                    (true, _) => 2,
                    (false, GROUP4) => 0,
                    (false, _) => 1,
                }
            );
            let predictor = tags.contains_key(&317).then(|| short(317));
            assert_eq!(
                predictor,
                match (compression, bits) {
                    (GROUP4, 1) => None,
                    (DEFLATE, 8) => Some(2),
                    (DEFLATE, _) => Some(1),
                    other => panic!("{other:?}"),
                }
            );
            let rows = value(278);
            let strips = height.div_ceil(rows) as usize;
            let list = |tag: u16, i: usize| {
                assert_eq!(long(tags[&tag] + 4) as usize, strips);
                if strips == 1 {
                    value(tag) as usize
                } else {
                    long(value(tag) as usize + 4 * i) as usize
                }
            };
            let stride = (width as usize * usize::from(channels) * usize::from(bits)).div_ceil(8);
            let mut samples = Vec::new();
            for i in 0..strips {
                let rows = rows.min(height - i as u32 * rows) as usize;
                let strip = &bytes[list(273, i)..][..list(279, i)];
                if compression == GROUP4 {
                    let mut black = vec![0; stride * rows];
                    evb_image_codecs::ccitt::decode_g4_rows_slice(strip, width, stride, &mut black)
                        .unwrap();
                    for row in black.chunks_exact(stride) {
                        samples.extend(row.iter().map(|byte| !byte));
                        if !width.is_multiple_of(8) {
                            *samples.last_mut().unwrap() &= 0xff << (8 - width % 8);
                        }
                    }
                } else {
                    samples.extend(
                        inflate_tiff_strip(
                            strip,
                            stride,
                            rows,
                            usize::from(channels),
                            predictor == Some(1),
                        )
                        .unwrap(),
                    );
                }
            }
            pages.push(Page {
                width,
                height,
                compression,
                photometric,
                channels,
                bits,
                dpi: [282, 283].map(|tag| {
                    let at = value(tag) as usize;
                    f64::from(long(at)) / f64::from(long(at + 4))
                }),
                samples,
            });
            next = long(next + 2 + 12 * count) as usize;
        }
        pages
    }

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
            assert_eq!(read_pages(&output).len(), 26);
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
                density: None,
                rows_per_strip: None,
                bits_per_component: None,
                compression: None,
            };
            Frame {
                name: String::new(),
                start: 0,
                length: strips.header_len() + payload,
            }
        };
        let first = frame(1 << 31);
        let header_len = first.length - (1 << 31);
        let second = frame(u32::MAX - 8 - first.length - header_len - 1);
        let tiny = frame(2);
        assert_eq!(
            part_end(&[first, second, tiny], u32::MAX),
            (2, u32::MAX - 1)
        );
    }

    fn assert_exact_tiff_frames(bytes: &[u8], scans: &[evb_pdf_page_ops::ExactScanRaster]) {
        let pages = read_pages(bytes);
        assert_eq!(pages.len(), scans.len());
        for (page, scan) in pages.iter().zip(scans) {
            assert_eq!((page.width, page.height), (scan.width, scan.height));
            assert_eq!(
                (page.channels, page.bits),
                (scan.components.into(), scan.bits_per_component.into())
            );
            assert_eq!(page.compression == GROUP4, scan.bits_per_component == 1);
            for (actual, wanted) in page.dpi.iter().zip([scan.dpi_x, scan.dpi_y]) {
                assert!((actual - wanted).abs() <= 1e-10);
            }
            assert_eq!(page.samples, scan.data);
        }
    }

    /// Workers and memory for a page whose strips are packed side by side.
    const FOUR: (usize, u64) = (4, 1 << 30);

    fn bilevel_scan(
        width: u32,
        height: u32,
        black: impl Fn(u32, u32) -> bool,
    ) -> evb_pdf_page_ops::ExactScanRaster {
        let stride = width.div_ceil(8) as usize;
        let mut data = vec![0; stride * height as usize];
        for y in 0..height {
            for x in 0..width {
                if !black(x, y) {
                    data[y as usize * stride + x as usize / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        evb_pdf_page_ops::ExactScanRaster {
            width,
            height,
            dpi_x: 599.75,
            dpi_y: 601.5,
            bits_per_component: 1,
            components: 1,
            data,
        }
    }

    fn rgba(scan: &evb_pdf_page_ops::ExactScanRaster) -> Vec<u8> {
        let stride = scan.width.div_ceil(8) as usize;
        scan.data
            .chunks_exact(stride)
            .flat_map(|row| {
                (0..scan.width as usize).flat_map(|x| {
                    let gray = ((row[x / 8] >> (7 - x % 8)) & 1) * 255;
                    [gray, gray, gray, 255]
                })
            })
            .collect()
    }

    #[test]
    fn black_and_white_pages_are_exact_group_4_from_a_scan_and_from_a_render() {
        type Black = fn(u32, u32) -> bool;
        let patterns: [(&str, Black); 4] = [
            ("white", |_, _| false),
            ("black", |_, _| true),
            ("text", |x, y| (x / 13 + y / 7) % 3 == 0),
            ("first of eight", |x, _| x % 8 == 0),
        ];
        for (width, height) in [(1, 1), (7, 64), (8, 65), (2481, 129)] {
            for (name, black) in patterns {
                let scan = bilevel_scan(width, height, black);
                let label = format!("{name} {width}x{height}");
                let stride = width.div_ceil(8) as usize;
                let exact = encode_exact(&scan, None, stride, true, FOUR, || Ok(())).unwrap();
                assert_exact_tiff_frames(&exact, std::slice::from_ref(&scan));
                let size = RasterSize {
                    width,
                    height,
                    dpi_x: 300,
                    dpi_y: 300,
                };
                let pages = read_pages(&encode(size, &rgba(&scan), true).unwrap());
                assert_eq!(pages.len(), 1, "{label}");
                assert_eq!(pages[0].compression, GROUP4, "{label}");
                assert_eq!(pages[0].samples, scan.data, "{label}");
            }
        }
    }

    #[test]
    fn a_dither_that_group_4_would_enlarge_stays_exact_deflate() {
        let scan = bilevel_scan(1024, 130, |x, y| {
            let mut mix = (y * 1024 + x + 1).wrapping_mul(0x9e37_79b1);
            mix = (mix ^ (mix >> 15)).wrapping_mul(0x85eb_ca77);
            (mix >> 17) & 1 == 1
        });
        let raw = scan.data.len();
        let size = RasterSize {
            width: scan.width,
            height: scan.height,
            dpi_x: 300,
            dpi_y: 300,
        };
        for bytes in [
            encode_exact(&scan, None, 128, true, FOUR, || Ok(())).unwrap(),
            encode(size, &rgba(&scan), true).unwrap(),
        ] {
            assert!(bytes.len() < raw + 1024);
            let pages = read_pages(&bytes);
            assert_eq!((pages[0].compression, pages[0].bits), (DEFLATE, 1));
            assert_eq!(pages[0].samples, scan.data);
        }
    }

    #[test]
    fn a_scan_of_pure_noise_is_exact_at_every_depth() {
        for (bits, components) in [(2u8, 1u8), (4, 1), (8, 1), (16, 1), (8, 3), (16, 3)] {
            let (width, height) = (512u32, 130u32);
            let stride = (width * u32::from(bits) * u32::from(components) / 8) as usize;
            let mut state = 1u32;
            let mut scan = bilevel_scan(width, height, |_, _| false);
            scan.bits_per_component = bits;
            scan.components = components;
            scan.data = (0..stride * height as usize)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .collect();
            let bytes = encode_exact(&scan, None, stride, true, FOUR, || Ok(())).unwrap();
            let alone = encode_exact(&scan, None, stride, true, (1, 0), || Ok(())).unwrap();
            assert!(bytes == alone, "{bits} x{components}: strips out of order");
            assert!(bytes.len() < scan.data.len() + 2048, "{bits} x{components}");
            assert_eq!(
                read_pages(&bytes)[0].samples,
                scan.data,
                "{bits} x{components}"
            );
        }
    }

    #[test]
    fn a_scan_wider_than_group_4_allows_stays_exact_deflate() {
        for (width, compression) in [(65_535, GROUP4), (65_536, DEFLATE)] {
            let scan = bilevel_scan(width, 2, |x, y| (x / 900 + y) % 2 == 0);
            let bytes = encode_exact(&scan, None, width.div_ceil(8) as usize, true, FOUR, || {
                Ok(())
            })
            .unwrap();
            let pages = read_pages(&bytes);
            assert_eq!(pages[0].compression, compression);
            assert_eq!(pages[0].samples, scan.data);
        }
    }

    #[test]
    fn exact_tiff_writer_keeps_per_ifd_depth_density_and_pixels() {
        let scans: Vec<_> = [(1u8, 1u8), (2, 1), (4, 1), (8, 1), (16, 1), (16, 3)]
            .into_iter()
            .enumerate()
            .map(|(i, (bits, components))| {
                let (width, height) = (5u32, 129u32);
                let stride =
                    (width as usize * usize::from(bits) * usize::from(components)).div_ceil(8);
                let mut data: Vec<u8> = (0..stride * height as usize)
                    .map(|x| (x * 13 % 256) as u8)
                    .collect();
                let used = (width * u32::from(bits) * u32::from(components)) % 8;
                if used != 0 {
                    for row in data.chunks_exact_mut(stride) {
                        row[stride - 1] &= 0xffu8 << (8 - used);
                    }
                }
                evb_pdf_page_ops::ExactScanRaster {
                    width,
                    height,
                    dpi_x: if i == 0 { 1624.125 } else { 282.125 },
                    dpi_y: 299.52,
                    bits_per_component: bits,
                    components,
                    data,
                }
            })
            .collect();
        let mut checkpoints = HashMap::new();
        let mut frames = Vec::new();
        for (i, scan) in scans.iter().enumerate() {
            let stride = scan.data.len() / scan.height as usize;
            let single = encode_exact(scan, None, stride, true, FOUR, || Ok(())).unwrap();
            assert_exact_tiff_frames(&single, std::slice::from_ref(scan));
            let bytes = encode_exact(scan, None, stride, false, FOUR, || Ok(())).unwrap();
            let name = i.to_string();
            frames.push(Frame::from_checkpoint(name.clone(), &bytes).unwrap());
            checkpoints.insert(name, bytes);
        }
        let options = serde_json::from_value(serde_json::json!({
            "source":"pdf","format":"multipage-tiff","desktop":true
        }))
        .unwrap();
        let mut output = Vec::new();
        combine(
            &Checkpoints(checkpoints),
            &options,
            &frames,
            &mut output,
            &mut ExportReport::default(),
        )
        .unwrap();
        assert_exact_tiff_frames(&output, &scans);
    }

    #[test]
    fn exact_tiff_writer_legacy_checkpoint_header_remains_unchanged() {
        let size = RasterSize {
            width: 5,
            height: 1,
            dpi_x: 300,
            dpi_y: 301,
        };
        for (pixel, extra) in [
            ([47u8, 47, 47, 255], serde_json::json!({"samples":"Gray"})),
            (
                [255; 4],
                serde_json::json!({"samples":"Binary","compression":GROUP4}),
            ),
        ] {
            let bytes = encode(size, &pixel.repeat(5), false).unwrap();
            let end = bytes.iter().position(|&b| b == b'\n').unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes[..end]).unwrap();
            let strips: Strips = serde_json::from_slice(&bytes[..end]).unwrap();
            let mut wanted = serde_json::json!({"size":size,"lengths":strips.lengths});
            wanted
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert_eq!(value, wanted);
            assert_eq!(serde_json::to_vec(&strips).unwrap(), bytes[..end]);
            let frame = Frame::from_checkpoint("legacy".into(), &bytes).unwrap();
            let mut output = Vec::new();
            strips.write(&mut output, 8, 0).unwrap();
            output.extend_from_slice(&bytes[frame.start..]);
            assert_eq!(frame.length as usize, output.len());
        }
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
            ([0, 0, 0, 255], (1, 1, 0)),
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
            let pages = read_pages(&output);
            assert_eq!(pages.len(), 1);
            let page = &pages[0];
            assert_eq!(
                (page.channels, page.bits, page.photometric),
                expected,
                "{last:?}"
            );
            let kept: Vec<_> = pixels
                .chunks_exact(4)
                .flat_map(|pixel| match page.channels {
                    1 => pixel[..1].to_vec(),
                    2 => vec![pixel[0], pixel[3]],
                    channels => pixel[..usize::from(channels)].to_vec(),
                })
                .collect();
            if page.bits == 8 {
                assert_eq!(page.samples, kept, "{last:?}");
            } else {
                // Three strips of white, then a last row that ends black.
                let (white, last_row) = page.samples.split_at(192 * 3);
                assert!(white.chunks_exact(3).all(|row| row == [255, 255, 128]));
                assert_eq!(last_row, [255, 255, 0]);
            }
        }
    }
}
