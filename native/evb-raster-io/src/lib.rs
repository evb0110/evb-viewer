#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod unfilter;

use std::{
    borrow::Cow,
    io::{self, Cursor, Read, Write},
};

use crc32fast::Hasher;
use flate2::{bufread::ZlibDecoder, write::ZlibEncoder, Compression};
use scan_primitives::{BinaryImage, GrayImage, RgbImage};
use thiserror::Error;
use unfilter::{filter_up_row, unfilter};
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const METERS_PER_INCH: f64 = 0.0254;
const MAX_EXIF_BYTES: usize = 64 * 1024;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PassthroughLimits {
    pub max_pixels: u64,
    pub max_dimension: u32,
    pub max_icc_profile_bytes: usize,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeLimits {
    pub max_pixels: u64,
    pub max_dimension: u32,
    pub max_compressed_bytes: usize,
}
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PngColorType {
    Gray8 = 0,
    Rgb8 = 2,
    Indexed = 3,
    GrayAlpha8 = 4,
    Rgba8 = 6,
}
impl PngColorType {
    fn channels(self) -> usize {
        match self {
            Self::Gray8 => 1,
            Self::Rgb8 => 3,
            Self::Indexed => 1,
            Self::GrayAlpha8 => 2,
            Self::Rgba8 => 4,
        }
    }

    /// The layout of a keyed source once its tRNS alpha is flattened away.
    fn without_alpha(self) -> Self {
        match self {
            Self::GrayAlpha8 => Self::Gray8,
            Self::Rgba8 => Self::Rgb8,
            other => other,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompressedPng {
    pub width: u32,
    pub height: u32,
    pub color_type: PngColorType,
    pub density: Option<PngDensity>,
    /// Concatenated original IDAT bytes; never decoded or re-encoded.
    pub idat: Vec<u8>,
    pub icc_profile: Option<Vec<u8>>,
    pub exif_metadata: Option<Vec<u8>>,
    pub transparency: Option<PngTransparencyKey>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PngDensity {
    pub x_dpi: u32,
    pub y_dpi: u32,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PngMetadata {
    /// The header and transparency permit direct embedding of validated IDAT.
    pub idat_passthrough: bool,
    pub width: u32,
    pub height: u32,
    pub color_type: PngColorType,
    pub density: Option<PngDensity>,
    pub icc_profile: Option<Vec<u8>>,
    pub exif_metadata: Option<Vec<u8>>,
    pub transparency: Option<PngTransparencyKey>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PngTransparencyKey {
    /// Full-depth sample value; 16-bit keys keep all 16 bits.
    Gray(u16),
    Rgb([u16; 3]),
}
impl PngTransparencyKey {
    fn gray(value: u8) -> Self {
        Self::Gray(u16::from(value))
    }
    fn rgb(pixel: &[u8]) -> Self {
        Self::Rgb([
            u16::from(pixel[0]),
            u16::from(pixel[1]),
            u16::from(pixel[2]),
        ])
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedRaster {
    pub gray: GrayImage,
    pub rgb: RgbImage,
}
#[derive(Clone, Copy, Debug)]
pub enum PixelBuffer<'a> {
    Gray {
        width: usize,
        height: usize,
        stride: usize,
        data: &'a [u8],
    },
    Rgb {
        width: usize,
        height: usize,
        stride: usize,
        data: &'a [u8],
    },
}
#[derive(Debug, Error)]
pub enum RasterError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    TooLarge(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}
impl RasterError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    fn too_large(message: impl Into<String>) -> Self {
        Self::TooLarge(message.into())
    }
}
pub fn read_png_passthrough<R: Read>(
    reader: R,
    limits: PassthroughLimits,
) -> Result<CompressedPng, RasterError> {
    let parsed = walk_chunks(reader, WalkMode::Passthrough(limits))?;
    if parsed.header.bit_depth != 8
        || parsed.header.interlace_method != 0
        || matches!(parsed.header.color_type, PngColorType::Indexed)
    {
        return Err(RasterError::invalid(
            "PNG representation requires pixel normalization",
        ));
    }
    let row_bytes = (parsed.header.width as usize)
        .checked_mul(parsed.header.color_type.channels())
        .ok_or_else(|| RasterError::invalid("PNG row overflow"))?;
    validate_inflated_rows(
        &parsed.idat,
        parsed.header.expected_data_len()?,
        row_bytes,
        parsed.header.height as usize,
    )?;
    Ok(CompressedPng {
        width: parsed.header.width,
        height: parsed.header.height,
        color_type: parsed.header.color_type,
        density: parsed.density,
        idat: parsed.idat,
        icc_profile: parsed.icc_profile,
        exif_metadata: parsed.exif_metadata,
        transparency: parsed.transparency,
    })
}
#[derive(Debug)]
pub enum PngPassthroughOrMetadata {
    Passthrough(CompressedPng),
    Metadata(PngMetadata),
}

pub fn read_png_passthrough_or_metadata<R: Read>(
    reader: R,
    limits: PassthroughLimits,
) -> Result<PngPassthroughOrMetadata, RasterError> {
    let parsed = walk_chunks(reader, WalkMode::PassthroughOrMetadata(limits))?;
    if parsed.header.can_embed_idat(parsed.transparency) {
        let row_bytes = (parsed.header.width as usize)
            .checked_mul(parsed.header.color_type.channels())
            .ok_or_else(|| RasterError::invalid("PNG row overflow"))?;
        // Data that cannot be embedded as it is still goes to the decoder, which reads more.
        if validate_inflated_rows(
            &parsed.idat,
            parsed.header.expected_data_len()?,
            row_bytes,
            parsed.header.height as usize,
        )
        .is_ok()
        {
            return Ok(PngPassthroughOrMetadata::Passthrough(CompressedPng {
                width: parsed.header.width,
                height: parsed.header.height,
                color_type: parsed.header.color_type,
                density: parsed.density,
                idat: parsed.idat,
                icc_profile: parsed.icc_profile,
                exif_metadata: parsed.exif_metadata,
                transparency: parsed.transparency,
            }));
        }
    }
    Ok(PngPassthroughOrMetadata::Metadata(parsed.into_metadata()))
}

pub fn read_png_metadata<R: Read>(
    reader: R,
    limits: PassthroughLimits,
) -> Result<PngMetadata, RasterError> {
    Ok(walk_chunks(reader, WalkMode::Metadata(limits))?.into_metadata())
}
pub fn read_png_dimensions<R: Read>(
    reader: R,
    limits: DecodeLimits,
) -> Result<(usize, usize), RasterError> {
    let header = walk_chunks(reader, WalkMode::Dimensions(limits))?.header;
    Ok((header.width as usize, header.height as usize))
}
pub fn png_may_have_chroma<R: Read>(reader: R, limits: DecodeLimits) -> Result<bool, RasterError> {
    let header = walk_chunks(reader, WalkMode::Dimensions(limits))?.header;
    Ok(!matches!(
        header.color_type,
        PngColorType::Gray8 | PngColorType::GrayAlpha8
    ))
}
pub fn decode_png<R: Read>(reader: R, limits: DecodeLimits) -> Result<DecodedRaster, RasterError> {
    let pixels = PngPixels::read(reader, limits)?;
    let (width, height, color_type) = (pixels.width, pixels.height, pixels.color_type);
    let transparency = pixels.transparency;
    let mut gray = GrayImage::new(width, height, 255);
    let mut rgb = RgbImage::new(width, height, [255; 3]);
    pixels.for_each_row(|y, row| {
        let rgb_row = &mut rgb.data_mut()[y * width * 3..(y + 1) * width * 3];
        write_png_row(
            gray.row_mut(y),
            Some(rgb_row),
            row,
            color_type,
            transparency,
        );
    })?;
    Ok(DecodedRaster { gray, rgb })
}
/// Decodes the same gray plane as `decode_png(..).gray` without allocating the
/// colour plane the bilevel and grayscale lanes discard.
pub fn decode_png_gray<R: Read>(reader: R, limits: DecodeLimits) -> Result<GrayImage, RasterError> {
    let parsed = walk_chunks(reader, WalkMode::Decode(limits))?;
    let header = parsed.header;
    if header.bit_depth == 8
        && header.interlace_method == 0
        && !matches!(header.color_type, PngColorType::Indexed)
    {
        return decode_png_gray_ordinary(parsed);
    }
    validate_decoded_rows(&parsed.idat, header)?;
    let mut decoder = png::Decoder::new(Cursor::new(parsed.reconstruct_for_decode()?));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.set_limits(png::Limits {
        bytes: limits
            .max_compressed_bytes
            .saturating_add((limits.max_pixels as usize).saturating_mul(8)),
    });
    let mut reader = decoder
        .read_info()
        .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?;
    let (output_color, _) = reader.output_color_type();
    let expanded = png_color_type(output_color)?;
    let keyed = parsed.transparency.is_some().then_some(expanded);
    let color_type = keyed.map_or(expanded, PngColorType::without_alpha);
    let mut gray = GrayImage::new(header.width as usize, header.height as usize, 255);
    if header.interlace_method == 0 {
        let mut y = 0;
        while let Some(row) = reader
            .next_row()
            .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?
        {
            let gray_row = normalize_png_row_to_gray(&keyed_row(row.data(), keyed), color_type);
            gray.row_mut(y).copy_from_slice(&gray_row);
            y += 1;
        }
    } else {
        while let Some(interlaced_row) = reader
            .next_interlaced_row()
            .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?
        {
            let gray_row =
                normalize_png_row_to_gray(&keyed_row(interlaced_row.data(), keyed), color_type);
            if let png::InterlaceInfo::Adam7(info) = interlaced_row.interlace() {
                png::expand_interlaced_row(
                    gray.data_mut(),
                    header.width as usize,
                    &gray_row,
                    info,
                    8,
                );
            }
        }
    }
    Ok(gray)
}

fn decode_png_gray_ordinary(parsed: WalkedPng) -> Result<GrayImage, RasterError> {
    let header = parsed.header;
    let transparency = parsed.transparency;
    let mut gray = GrayImage::new(header.width as usize, header.height as usize, 255);
    for_each_ordinary_png_row(&parsed.idat, header, |y, row| {
        write_png_row(gray.row_mut(y), None, row, header.color_type, transparency);
    })?;
    Ok(gray)
}

/// Inflates an 8-bit, noninterlaced, nonindexed PNG in small scanline batches
/// (~64 KiB) and hands each unfiltered row to `row`. The same pass enforces
/// everything `validate_decoded_rows` checks for the other paths: zlib errors,
/// filter types, and the exact inflated length, so one byte past the last
/// scanline is an error. No image-sized filtered plane is kept.
fn for_each_ordinary_png_row(
    idat: &[u8],
    header: PngHeader,
    mut row: impl FnMut(usize, &[u8]),
) -> Result<(), RasterError> {
    let channels = header.color_type.channels();
    let row_bytes = (header.width as usize)
        .checked_mul(channels)
        .ok_or_else(|| RasterError::invalid("PNG row overflow"))?;
    let scanline_bytes = row_bytes
        .checked_add(1)
        .ok_or_else(|| RasterError::invalid("PNG row length overflow"))?;
    let height = header.height as usize;
    let expected = scanline_bytes
        .checked_mul(height)
        .ok_or_else(|| RasterError::invalid("Invalid PNG image data length"))?;
    let mut decoder = ZlibDecoder::new(idat);
    const MAX_BATCH_BYTES: usize = 262_144;
    let target_batch_bytes = (expected / 8).min(MAX_BATCH_BYTES);
    let batch_rows = (target_batch_bytes / scanline_bytes).clamp(1, height.max(1));
    let mut batch = vec![0u8; batch_rows.saturating_mul(scanline_bytes)];
    let mut previous = vec![0u8; row_bytes];
    let mut decoded = 0usize;
    let mut y = 0usize;
    while y < height {
        let rows_in_batch = batch_rows.min(height - y);
        let batch_len = rows_in_batch * scanline_bytes;
        let mut filled = 0usize;
        while filled < batch_len {
            let read = decoder.read(&mut batch[filled..batch_len])?;
            if read == 0 {
                return Err(RasterError::invalid(format!(
                    "PNG image data length mismatch: expected {expected} bytes, got {}",
                    decoded + filled
                )));
            }
            filled += read;
        }
        decoded += batch_len;
        {
            let first_line = &mut batch[..scanline_bytes];
            let (filter, samples) = first_line
                .split_first_mut()
                .expect("a PNG scanline starts with its filter byte");
            unfilter(samples, &previous, channels, *filter)?;
            row(y, samples);
        }
        for r in 1..rows_in_batch {
            let split = r * scanline_bytes;
            let (before, cur_tail) = batch.split_at_mut(split);
            let prev_samples = &before[split - row_bytes..split];
            let (filter, samples) = cur_tail[..scanline_bytes]
                .split_first_mut()
                .expect("a PNG scanline starts with its filter byte");
            unfilter(samples, prev_samples, channels, *filter)?;
            row(y + r, samples);
        }
        y += rows_in_batch;
        if y < height {
            let last_start = (rows_in_batch - 1) * scanline_bytes + 1;
            previous.copy_from_slice(&batch[last_start..last_start + row_bytes]);
        }
    }
    if decoder.read(&mut [0u8; 1])? != 0 {
        return Err(RasterError::invalid(format!(
            "PNG image data is longer than expected: expected {expected} bytes"
        )));
    }
    Ok(())
}

fn normalize_png_row_to_gray(source: &[u8], color_type: PngColorType) -> Vec<u8> {
    let channels = color_type.channels();
    match color_type {
        PngColorType::Gray8 | PngColorType::GrayAlpha8 => source
            .chunks_exact(channels)
            .map(|pixel| pixel[0])
            .collect(),
        PngColorType::Rgb8 | PngColorType::Rgba8 => {
            source.chunks_exact(channels).map(luma).collect()
        }
        PngColorType::Indexed => {
            unreachable!("indexed PNG pixels are normalized before row conversion")
        }
    }
}

/// Decodes a PNG to opaque RGB pixels. Alpha-bearing input is composited onto
/// white so callers that write PDF/JPEG output never silently discard it.
pub fn decode_png_composited_rgb<R: Read>(
    reader: R,
    limits: DecodeLimits,
) -> Result<RgbImage, RasterError> {
    let pixels = PngPixels::read(reader, limits)?;
    let (width, height, color_type) = (pixels.width, pixels.height, pixels.color_type);
    let transparency = pixels.transparency;
    let mut rgb = RgbImage::new(width, height, [255; 3]);
    pixels.for_each_row(|y, row| {
        let rgb_row = &mut rgb.data_mut()[y * width * 3..(y + 1) * width * 3];
        write_composited_rgb_row(rgb_row, row, color_type, transparency);
    })?;
    Ok(rgb)
}

/// PNG samples both decoders share before they differ in which planes they
/// materialize.
struct PngPixels {
    width: usize,
    height: usize,
    color_type: PngColorType,
    rows: PngRows,
    transparency: Option<PngTransparencyKey>,
}

enum PngRows {
    /// Ordinary 8-bit noninterlaced data, inflated row by row on demand.
    Ordinary { idat: Vec<u8>, header: PngHeader },
    /// Rows the png crate already expanded, `row_bytes` apart. `keyed` is the
    /// expanded layout when tRNS added its alpha channel.
    Expanded {
        pixels: Vec<u8>,
        row_bytes: usize,
        keyed: Option<PngColorType>,
    },
}
impl PngPixels {
    fn read<R: Read>(reader: R, limits: DecodeLimits) -> Result<Self, RasterError> {
        let parsed = walk_chunks(reader, WalkMode::Decode(limits))?;
        let header = parsed.header;
        if header.bit_depth == 8
            && header.interlace_method == 0
            && !matches!(header.color_type, PngColorType::Indexed)
        {
            return Ok(Self {
                width: header.width as usize,
                height: header.height as usize,
                color_type: header.color_type,
                rows: PngRows::Ordinary {
                    idat: parsed.idat,
                    header,
                },
                transparency: parsed.transparency,
            });
        }
        validate_decoded_rows(&parsed.idat, header)?;
        let mut decoder = png::Decoder::new(Cursor::new(parsed.reconstruct_for_decode()?));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        decoder.set_limits(png::Limits {
            bytes: limits
                .max_compressed_bytes
                .saturating_add((limits.max_pixels as usize).saturating_mul(16)),
        });
        let mut reader = decoder
            .read_info()
            .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?;
        let output_size = reader
            .output_buffer_size()
            .ok_or_else(|| RasterError::invalid("PNG decoded image size overflow"))?;
        let mut filtered = vec![0; output_size];
        let output = reader
            .next_frame(&mut filtered)
            .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?;
        filtered.truncate(output.buffer_size());
        let expanded = png_color_type(output.color_type)?;
        let keyed = parsed.transparency.is_some().then_some(expanded);
        Ok(Self {
            width: header.width as usize,
            height: header.height as usize,
            color_type: keyed.map_or(expanded, PngColorType::without_alpha),
            rows: PngRows::Expanded {
                pixels: filtered,
                row_bytes: output.line_size,
                keyed,
            },
            // Keyed samples are already white in the expanded rows.
            transparency: None,
        })
    }

    fn for_each_row(self, mut row: impl FnMut(usize, &[u8])) -> Result<(), RasterError> {
        match self.rows {
            PngRows::Ordinary { idat, header } => for_each_ordinary_png_row(&idat, header, row),
            PngRows::Expanded {
                pixels,
                row_bytes,
                keyed,
            } => {
                for y in 0..self.height {
                    let source = &pixels[y * row_bytes..(y + 1) * row_bytes];
                    row(y, &keyed_row(source, keyed));
                }
                Ok(())
            }
        }
    }
}

fn png_color_type(color: png::ColorType) -> Result<PngColorType, RasterError> {
    match color {
        png::ColorType::Grayscale => Ok(PngColorType::Gray8),
        png::ColorType::Rgb => Ok(PngColorType::Rgb8),
        png::ColorType::GrayscaleAlpha => Ok(PngColorType::GrayAlpha8),
        png::ColorType::Rgba => Ok(PngColorType::Rgba8),
        png::ColorType::Indexed => Err(RasterError::invalid("PNG decoder returned indexed pixels")),
    }
}

/// tRNS expansion gives a keyed source an alpha channel that is 0 exactly on
/// its key matches, at full sample depth, so the alpha survives 16-bit
/// stripping where the key itself would not. Composite that alpha onto white
/// and return the row in the source's own channels; other rows pass through.
fn keyed_row(source: &[u8], keyed: Option<PngColorType>) -> Cow<'_, [u8]> {
    let Some(expanded) = keyed else {
        return Cow::Borrowed(source);
    };
    let channels = expanded.channels();
    Cow::Owned(
        source
            .chunks_exact(channels)
            .flat_map(|pixel| {
                let alpha = pixel[channels - 1];
                pixel[..channels - 1]
                    .iter()
                    .map(move |&value| composite_channel(value, alpha))
            })
            .collect(),
    )
}
fn write_png_row(
    gray_row: &mut [u8],
    rgb_row: Option<&mut [u8]>,
    source: &[u8],
    color_type: PngColorType,
    transparency: Option<PngTransparencyKey>,
) {
    if transparency.is_none() {
        match color_type {
            PngColorType::Gray8 => {
                let len = gray_row.len();
                gray_row.copy_from_slice(&source[..len]);
                if let Some(rgb_row) = rgb_row {
                    expand_gray_to_rgb(rgb_row, gray_row);
                }
            }
            PngColorType::GrayAlpha8 => {
                for (target, pixel) in gray_row.iter_mut().zip(source.chunks_exact(2)) {
                    *target = pixel[0];
                }
                if let Some(rgb_row) = rgb_row {
                    expand_gray_to_rgb(rgb_row, gray_row);
                }
            }
            PngColorType::Indexed => {
                unreachable!("indexed PNG pixels are normalized before row conversion")
            }
            PngColorType::Rgb8 => {
                luma_rgb_slice(gray_row, source);
                if let Some(rgb_row) = rgb_row {
                    let len = rgb_row.len();
                    rgb_row.copy_from_slice(&source[..len]);
                }
            }
            PngColorType::Rgba8 => {
                luma_and_strip_rgba_slice(gray_row, rgb_row, source);
            }
        }
        return;
    }

    let channels = color_type.channels();
    match color_type {
        PngColorType::Gray8 | PngColorType::GrayAlpha8 => {
            for (target, pixel) in gray_row.iter_mut().zip(source.chunks_exact(channels)) {
                *target = if transparency == Some(PngTransparencyKey::gray(pixel[0])) {
                    255
                } else {
                    pixel[0]
                };
            }
            if let Some(rgb_row) = rgb_row {
                for (target, &value) in rgb_row.chunks_exact_mut(3).zip(gray_row.iter()) {
                    target.fill(value);
                }
            }
        }
        PngColorType::Indexed => {
            unreachable!("indexed PNG pixels are normalized before row conversion")
        }
        PngColorType::Rgb8 | PngColorType::Rgba8 => {
            for (target, pixel) in gray_row.iter_mut().zip(source.chunks_exact(channels)) {
                *target = if transparency == Some(PngTransparencyKey::rgb(pixel)) {
                    255
                } else {
                    luma(pixel)
                };
            }
            if let Some(rgb_row) = rgb_row {
                for (target, pixel) in rgb_row
                    .chunks_exact_mut(3)
                    .zip(source.chunks_exact(channels))
                {
                    if transparency == Some(PngTransparencyKey::rgb(pixel)) {
                        target.fill(255);
                    } else {
                        target.copy_from_slice(&pixel[..3]);
                    }
                }
            }
        }
    }
}

#[inline(always)]
fn composite_channel(value: u8, alpha: u8) -> u8 {
    // Exact for all 65,536 `(value, alpha)` pairs in `0..=255 x 0..=255`:
    // `(v * a + 255 * (255 - a) + 127) / 255 == (t + (t >> 8)) >> 8`
    // where `t = v * a + 255 * (255 - a) + 128` (`<= 65153`, `t + (t >> 8) <= 65407`).
    let fg = u32::from(value).wrapping_mul(u32::from(alpha));
    let bg = 255u32.wrapping_mul(u32::from(255u8.wrapping_sub(alpha)));
    let t = fg.wrapping_add(bg).wrapping_add(128);
    (t.wrapping_add(t >> 8) >> 8) as u8
}

#[inline]
fn composite_rgba_to_rgb_row(target: &mut [u8], source: &[u8]) {
    let pixels = (target.len() / 3).min(source.len() / 4);
    #[cfg(target_arch = "aarch64")]
    let done = {
        use core::arch::aarch64::*;
        let simd_blocks = pixels / 16;
        let mut src_ptr = source.as_ptr();
        let mut dst_ptr = target.as_mut_ptr();
        if simd_blocks > 0 {
            // SAFETY: NEON is baseline on aarch64 and `simd_blocks * 64 <= source.len()`,
            // `simd_blocks * 48 <= target.len()`.
            unsafe {
                let c255 = vdup_n_u8(255);
                let c128 = vdupq_n_u16(128);
                for _ in 0..simd_blocks {
                    let ch = vld4q_u8(src_ptr);
                    let a_lo = vget_low_u8(ch.3);
                    let a_hi = vget_high_u8(ch.3);
                    let inv_a = vmvnq_u8(ch.3);
                    let bg_lo = vaddq_u16(vmull_u8(vget_low_u8(inv_a), c255), c128);
                    let bg_hi = vaddq_u16(vmull_u8(vget_high_u8(inv_a), c255), c128);

                    let tr_lo = vmlal_u8(bg_lo, vget_low_u8(ch.0), a_lo);
                    let tr_hi = vmlal_u8(bg_hi, vget_high_u8(ch.0), a_hi);
                    let out_r = vcombine_u8(
                        vshrn_n_u16::<8>(vaddq_u16(tr_lo, vshrq_n_u16::<8>(tr_lo))),
                        vshrn_n_u16::<8>(vaddq_u16(tr_hi, vshrq_n_u16::<8>(tr_hi))),
                    );

                    let tg_lo = vmlal_u8(bg_lo, vget_low_u8(ch.1), a_lo);
                    let tg_hi = vmlal_u8(bg_hi, vget_high_u8(ch.1), a_hi);
                    let out_g = vcombine_u8(
                        vshrn_n_u16::<8>(vaddq_u16(tg_lo, vshrq_n_u16::<8>(tg_lo))),
                        vshrn_n_u16::<8>(vaddq_u16(tg_hi, vshrq_n_u16::<8>(tg_hi))),
                    );

                    let tb_lo = vmlal_u8(bg_lo, vget_low_u8(ch.2), a_lo);
                    let tb_hi = vmlal_u8(bg_hi, vget_high_u8(ch.2), a_hi);
                    let out_b = vcombine_u8(
                        vshrn_n_u16::<8>(vaddq_u16(tb_lo, vshrq_n_u16::<8>(tb_lo))),
                        vshrn_n_u16::<8>(vaddq_u16(tb_hi, vshrq_n_u16::<8>(tb_hi))),
                    );

                    vst3q_u8(dst_ptr, uint8x16x3_t(out_r, out_g, out_b));
                    src_ptr = src_ptr.add(64);
                    dst_ptr = dst_ptr.add(48);
                }
            }
        }
        simd_blocks * 16
    };
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0usize;

    for (pixel, source_pixel) in target[done * 3..pixels * 3]
        .chunks_exact_mut(3)
        .zip(source[done * 4..pixels * 4].chunks_exact(4))
    {
        let alpha = source_pixel[3];
        if alpha == 255 {
            pixel.copy_from_slice(&source_pixel[..3]);
        } else {
            pixel[0] = composite_channel(source_pixel[0], alpha);
            pixel[1] = composite_channel(source_pixel[1], alpha);
            pixel[2] = composite_channel(source_pixel[2], alpha);
        }
    }
}

#[inline]
fn luma_and_strip_rgba_slice(
    dst_gray: &mut [u8],
    #[cfg_attr(not(target_arch = "aarch64"), allow(unused_mut))] mut dst_rgb: Option<&mut [u8]>,
    rgba: &[u8],
) {
    let pixels = dst_gray.len().min(rgba.len() / 4);
    #[cfg(target_arch = "aarch64")]
    let done = {
        use core::arch::aarch64::*;
        let simd_blocks = pixels / 16;
        if simd_blocks > 0 {
            let w77 = unsafe { vdup_n_u8(77) };
            let w150 = unsafe { vdup_n_u8(150) };
            let w29 = unsafe { vdup_n_u8(29) };
            let mut src_ptr = rgba.as_ptr();
            let mut gray_ptr = dst_gray.as_mut_ptr();
            if let Some(ref mut rgb_row) = dst_rgb {
                let mut rgb_ptr = rgb_row.as_mut_ptr();
                // SAFETY: `simd_blocks * 64 <= rgba.len()`, `simd_blocks * 48 <= rgb_row.len()`,
                // `simd_blocks * 16 <= dst_gray.len()`.
                unsafe {
                    for _ in 0..simd_blocks {
                        let ch = vld4q_u8(src_ptr);
                        let lo = vmlal_u8(
                            vmlal_u8(vmull_u8(vget_low_u8(ch.0), w77), vget_low_u8(ch.1), w150),
                            vget_low_u8(ch.2),
                            w29,
                        );
                        let hi = vmlal_u8(
                            vmlal_u8(vmull_u8(vget_high_u8(ch.0), w77), vget_high_u8(ch.1), w150),
                            vget_high_u8(ch.2),
                            w29,
                        );
                        vst1q_u8(
                            gray_ptr,
                            vcombine_u8(vrshrn_n_u16::<8>(lo), vrshrn_n_u16::<8>(hi)),
                        );
                        vst3q_u8(rgb_ptr, uint8x16x3_t(ch.0, ch.1, ch.2));
                        src_ptr = src_ptr.add(64);
                        gray_ptr = gray_ptr.add(16);
                        rgb_ptr = rgb_ptr.add(48);
                    }
                }
            } else {
                // SAFETY: `simd_blocks * 64 <= rgba.len()`, `simd_blocks * 16 <= dst_gray.len()`.
                unsafe {
                    for _ in 0..simd_blocks {
                        let ch = vld4q_u8(src_ptr);
                        let lo = vmlal_u8(
                            vmlal_u8(vmull_u8(vget_low_u8(ch.0), w77), vget_low_u8(ch.1), w150),
                            vget_low_u8(ch.2),
                            w29,
                        );
                        let hi = vmlal_u8(
                            vmlal_u8(vmull_u8(vget_high_u8(ch.0), w77), vget_high_u8(ch.1), w150),
                            vget_high_u8(ch.2),
                            w29,
                        );
                        vst1q_u8(
                            gray_ptr,
                            vcombine_u8(vrshrn_n_u16::<8>(lo), vrshrn_n_u16::<8>(hi)),
                        );
                        src_ptr = src_ptr.add(64);
                        gray_ptr = gray_ptr.add(16);
                    }
                }
            }
        }
        simd_blocks * 16
    };
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0usize;

    for (target, pixel) in dst_gray[done..pixels]
        .iter_mut()
        .zip(rgba[done * 4..pixels * 4].chunks_exact(4))
    {
        *target = luma(pixel);
    }
    if let Some(rgb_row) = dst_rgb {
        for (target, pixel) in rgb_row[done * 3..pixels * 3]
            .chunks_exact_mut(3)
            .zip(rgba[done * 4..pixels * 4].chunks_exact(4))
        {
            target.copy_from_slice(&pixel[..3]);
        }
    }
}

fn write_composited_rgb_row(
    target: &mut [u8],
    source: &[u8],
    color_type: PngColorType,
    transparency: Option<PngTransparencyKey>,
) {
    match color_type {
        PngColorType::Gray8 => {
            if transparency.is_none() {
                expand_gray_to_rgb(target, source);
                return;
            }
            for (pixel, value) in target.chunks_exact_mut(3).zip(source.iter().copied()) {
                pixel.fill(if transparency == Some(PngTransparencyKey::gray(value)) {
                    255
                } else {
                    value
                });
            }
        }
        PngColorType::GrayAlpha8 => {
            for (pixel, source_pixel) in target.chunks_exact_mut(3).zip(source.chunks_exact(2)) {
                pixel.fill(composite_channel(source_pixel[0], source_pixel[1]));
            }
        }
        PngColorType::Rgb8 => {
            if transparency.is_none() {
                let len = target.len();
                target.copy_from_slice(&source[..len]);
                return;
            }
            for (pixel, source_pixel) in target.chunks_exact_mut(3).zip(source.chunks_exact(3)) {
                if transparency == Some(PngTransparencyKey::rgb(source_pixel)) {
                    pixel.fill(255);
                } else {
                    pixel.copy_from_slice(source_pixel);
                }
            }
        }
        PngColorType::Rgba8 => {
            composite_rgba_to_rgb_row(target, source);
        }
        PngColorType::Indexed => {
            unreachable!("indexed PNG pixels are normalized before row conversion")
        }
    }
}

#[inline(always)]
fn luma(pixel: &[u8]) -> u8 {
    (u32::from(pixel[0])
        .wrapping_mul(77)
        .wrapping_add(u32::from(pixel[1]).wrapping_mul(150))
        .wrapping_add(u32::from(pixel[2]).wrapping_mul(29))
        .wrapping_add(128)
        >> 8) as u8
}

#[inline]
fn expand_gray_to_rgb(rgb_row: &mut [u8], gray_row: &[u8]) {
    let pixels = gray_row.len().min(rgb_row.len() / 3);
    #[cfg(target_arch = "aarch64")]
    let done = {
        use core::arch::aarch64::*;
        let simd_blocks = pixels / 16;
        let mut src_ptr = gray_row.as_ptr();
        let mut dst_ptr = rgb_row.as_mut_ptr();
        for _ in 0..simd_blocks {
            // SAFETY: `simd_blocks * 16 <= gray_row.len()` and `simd_blocks * 48 <= rgb_row.len()`.
            unsafe {
                let g = vld1q_u8(src_ptr);
                vst3q_u8(dst_ptr, uint8x16x3_t(g, g, g));
                src_ptr = src_ptr.add(16);
                dst_ptr = dst_ptr.add(48);
            }
        }
        simd_blocks * 16
    };
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0usize;

    for (target, &value) in rgb_row[done * 3..]
        .chunks_exact_mut(3)
        .zip(&gray_row[done..pixels])
    {
        target[0] = value;
        target[1] = value;
        target[2] = value;
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn luma_rgb_slice_neon(dst: &mut [u8], rgb: &[u8]) -> usize {
    use core::arch::aarch64::*;
    let pixels = dst.len().min(rgb.len() / 3);
    let simd_blocks = pixels / 16;
    if simd_blocks == 0 {
        return 0;
    }
    // SAFETY: NEON is always available on aarch64 and bounds are verified by `simd_blocks`.
    unsafe {
        let w77 = vdup_n_u8(77);
        let w150 = vdup_n_u8(150);
        let w29 = vdup_n_u8(29);
        let mut src_ptr = rgb.as_ptr();
        let mut dst_ptr = dst.as_mut_ptr();
        for _ in 0..simd_blocks {
            let channels = vld3q_u8(src_ptr);
            let lo = vmlal_u8(
                vmlal_u8(
                    vmull_u8(vget_low_u8(channels.0), w77),
                    vget_low_u8(channels.1),
                    w150,
                ),
                vget_low_u8(channels.2),
                w29,
            );
            let hi = vmlal_u8(
                vmlal_u8(
                    vmull_u8(vget_high_u8(channels.0), w77),
                    vget_high_u8(channels.1),
                    w150,
                ),
                vget_high_u8(channels.2),
                w29,
            );
            let out = vcombine_u8(vrshrn_n_u16::<8>(lo), vrshrn_n_u16::<8>(hi));
            vst1q_u8(dst_ptr, out);
            src_ptr = src_ptr.add(48);
            dst_ptr = dst_ptr.add(16);
        }
    }
    simd_blocks * 16
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn luma_rgb_slice_wasm_simd(dst: &mut [u8], rgb: &[u8]) -> usize {
    use core::arch::wasm32::*;
    let pixels = dst.len().min(rgb.len() / 3);
    let simd_blocks = pixels / 16;
    if simd_blocks == 0 {
        return 0;
    }
    let w77 = u16x8_splat(77);
    let w150 = u16x8_splat(150);
    let w29 = u16x8_splat(29);
    let w128 = u16x8_splat(128);
    let mut src_ptr = rgb.as_ptr();
    let mut dst_ptr = dst.as_mut_ptr();
    for _ in 0..simd_blocks {
        // SAFETY: `simd_blocks * 48 <= rgb.len()` and `simd_blocks * 16 <= dst.len()`.
        unsafe {
            let a = v128_load(src_ptr.cast());
            let b = v128_load(src_ptr.add(16).cast());
            let c = v128_load(src_ptr.add(32).cast());

            let r_ab = i8x16_shuffle::<0, 3, 6, 9, 12, 15, 18, 21, 24, 27, 30, 0, 0, 0, 0, 0>(a, b);
            let r = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 17, 20, 23, 26, 29>(r_ab, c);

            let g_ab =
                i8x16_shuffle::<1, 4, 7, 10, 13, 16, 19, 22, 25, 28, 31, 0, 0, 0, 0, 0>(a, b);
            let g = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 18, 21, 24, 27, 30>(g_ab, c);

            let b_ab = i8x16_shuffle::<2, 5, 8, 11, 14, 17, 20, 23, 26, 29, 0, 0, 0, 0, 0, 0>(a, b);
            let bl = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 16, 19, 22, 25, 28, 31>(b_ab, c);

            let lo = u16x8_shr(
                u16x8_add(
                    u16x8_add(
                        u16x8_mul(u16x8_extend_low_u8x16(r), w77),
                        u16x8_mul(u16x8_extend_low_u8x16(g), w150),
                    ),
                    u16x8_add(u16x8_mul(u16x8_extend_low_u8x16(bl), w29), w128),
                ),
                8,
            );
            let hi = u16x8_shr(
                u16x8_add(
                    u16x8_add(
                        u16x8_mul(u16x8_extend_high_u8x16(r), w77),
                        u16x8_mul(u16x8_extend_high_u8x16(g), w150),
                    ),
                    u16x8_add(u16x8_mul(u16x8_extend_high_u8x16(bl), w29), w128),
                ),
                8,
            );
            v128_store(dst_ptr.cast(), u8x16_narrow_i16x8(lo, hi));
            src_ptr = src_ptr.add(48);
            dst_ptr = dst_ptr.add(16);
        }
    }
    simd_blocks * 16
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime.
unsafe fn luma_rgb_slice_avx2(dst: &mut [u8], rgb: &[u8]) -> usize {
    use core::arch::x86_64::*;
    let blocks = dst.len().min(rgb.len() / 3) / 16;
    if blocks == 0 {
        return 0;
    }
    let mut m = [_mm_setzero_si128(); 9];
    for (i, slot) in m.iter_mut().enumerate() {
        let (c, lo) = (i / 3, (i % 3) * 16);
        let row = std::array::from_fn::<i8, 16, _>(|j| {
            (3 * j + c)
                .checked_sub(lo)
                .filter(|&d| d < 16)
                .map_or(-1, |d| d as i8)
        });
        *slot = _mm_loadu_si128(row.as_ptr().cast());
    }
    let w = [
        _mm256_set1_epi16(77),
        _mm256_set1_epi16(150),
        _mm256_set1_epi16(29),
    ];
    let (w128, mut src, mut out) = (_mm256_set1_epi16(128), rgb.as_ptr(), dst.as_mut_ptr());
    for _ in 0..blocks {
        let (a, b, c) = (
            _mm_loadu_si128(src.cast()),
            _mm_loadu_si128(src.add(16).cast()),
            _mm_loadu_si128(src.add(32).cast()),
        );
        let mut sum = w128;
        for (k, &wk) in w.iter().enumerate() {
            let v = _mm_or_si128(
                _mm_or_si128(
                    _mm_shuffle_epi8(a, m[k * 3]),
                    _mm_shuffle_epi8(b, m[k * 3 + 1]),
                ),
                _mm_shuffle_epi8(c, m[k * 3 + 2]),
            );
            sum = _mm256_add_epi16(sum, _mm256_mullo_epi16(_mm256_cvtepu8_epi16(v), wk));
        }
        let s = _mm256_srli_epi16::<8>(sum);
        let p = _mm_packus_epi16(_mm256_castsi256_si128(s), _mm256_extracti128_si256::<1>(s));
        _mm_storeu_si128(out.cast(), p);
        src = src.add(48);
        out = out.add(16);
    }
    blocks * 16
}

#[inline]
fn luma_rgb_slice(dst: &mut [u8], rgb: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    let done = luma_rgb_slice_neon(dst, rgb);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = luma_rgb_slice_wasm_simd(dst, rgb);
    #[cfg(target_arch = "x86_64")]
    let done = if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: `is_x86_feature_detected!("avx2")` verified AVX2 support.
        unsafe { luma_rgb_slice_avx2(dst, rgb) }
    } else {
        0usize
    };
    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;

    let mut dst_rem = &mut dst[done..];
    let mut rgb_rem = &rgb[done * 3..];
    while dst_rem.len() >= 4 && rgb_rem.len() >= 12 {
        let p = &rgb_rem[..12];
        dst_rem[0] = luma(&p[0..3]);
        dst_rem[1] = luma(&p[3..6]);
        dst_rem[2] = luma(&p[6..9]);
        dst_rem[3] = luma(&p[9..12]);
        dst_rem = &mut dst_rem[4..];
        rgb_rem = &rgb_rem[12..];
    }
    for (target, pixel) in dst_rem.iter_mut().zip(rgb_rem.chunks_exact(3)) {
        *target = luma(pixel);
    }
}
pub fn write_png<W: Write>(writer: W, pixels: PixelBuffer<'_>) -> Result<W, RasterError> {
    write_png_impl(writer, pixels, Compression::default(), false, None)
}

pub fn write_png_with_dpi<W: Write>(
    writer: W,
    pixels: PixelBuffer<'_>,
    dpi: u32,
) -> Result<W, RasterError> {
    if dpi == 0 {
        return Err(RasterError::invalid("PNG DPI must be non-zero"));
    }
    write_png_impl(writer, pixels, Compression::default(), false, Some(dpi))
}

/// Encodes a lossless PNG for a managed intermediate raster.
///
/// Scan-cleanup layers are decoded again by the document assembler and do not
/// benefit from spending most of a page's latency on the default DEFLATE
/// search. The Up filter keeps scan rows compact while fast DEFLATE preserves
/// every sample exactly.
pub fn write_png_fast<W: Write>(writer: W, pixels: PixelBuffer<'_>) -> Result<W, RasterError> {
    write_png_impl(writer, pixels, Compression::fast(), true, None)
}

fn write_png_impl<W: Write>(
    mut writer: W,
    pixels: PixelBuffer<'_>,
    compression: Compression,
    filter_up: bool,
    dpi: Option<u32>,
) -> Result<W, RasterError> {
    let (width, height, stride, data, color_type) = match pixels {
        PixelBuffer::Gray {
            width,
            height,
            stride,
            data,
        } => (width, height, stride, data, PngColorType::Gray8),
        PixelBuffer::Rgb {
            width,
            height,
            stride,
            data,
        } => (width, height, stride, data, PngColorType::Rgb8),
    };
    let width_u32 = u32::try_from(width).map_err(|_| RasterError::invalid("Invalid PNG width"))?;
    let height_u32 =
        u32::try_from(height).map_err(|_| RasterError::invalid("Invalid PNG height"))?;
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("PNG dimensions must be non-zero"));
    }
    let row_bytes = width
        .checked_mul(color_type.channels())
        .ok_or_else(|| RasterError::invalid("PNG row overflow"))?;
    if stride < row_bytes {
        return Err(RasterError::invalid("PNG stride is shorter than its row"));
    }
    let required = (height - 1)
        .checked_mul(stride)
        .and_then(|value| value.checked_add(row_bytes))
        .ok_or_else(|| RasterError::invalid("PNG pixel buffer length overflow"))?;
    if data.len() < required {
        return Err(RasterError::invalid("PNG pixel buffer is too short"));
    }
    let raw_len = row_bytes.saturating_add(1).saturating_mul(height);
    let initial_compressed_cap = (raw_len / 4).clamp(256, 4 * 1024 * 1024);
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(initial_compressed_cap), compression);
    let mut filtered_row = if filter_up {
        let mut buf = Vec::new();
        buf.try_reserve_exact(row_bytes)
            .map_err(|_| RasterError::too_large("Unable to allocate PNG filter row buffer"))?;
        buf.resize(row_bytes, 0);
        buf
    } else {
        Vec::new()
    };
    for y in 0..height {
        let start = y * stride;
        let current = &data[start..start + row_bytes];
        if filter_up {
            encoder.write_all(&[2])?;
            if y == 0 {
                encoder.write_all(current)?;
            } else {
                let previous_start = (y - 1) * stride;
                let previous = &data[previous_start..previous_start + row_bytes];
                filter_up_row(&mut filtered_row, current, previous);
                encoder.write_all(&filtered_row)?;
            }
        } else {
            encoder.write_all(&[0])?;
            encoder.write_all(current)?;
        }
    }
    let compressed = encoder.finish()?;
    writer.write_all(PNG_SIGNATURE)?;
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width_u32.to_be_bytes());
    ihdr.extend_from_slice(&height_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, color_type as u8, 0, 0, 0]);
    write_chunk(&mut writer, b"IHDR", &ihdr)?;
    if let Some(dpi) = dpi {
        let pixels_per_meter = ((f64::from(dpi) / METERS_PER_INCH).round() as u32).max(1);
        let mut phys = [0u8; 9];
        phys[..4].copy_from_slice(&pixels_per_meter.to_be_bytes());
        phys[4..8].copy_from_slice(&pixels_per_meter.to_be_bytes());
        phys[8] = 1;
        write_chunk(&mut writer, b"pHYs", &phys)?;
    }
    write_chunk(&mut writer, b"IDAT", &compressed)?;
    write_chunk(&mut writer, b"IEND", &[])?;
    Ok(writer)
}
pub fn encode_png(pixels: PixelBuffer<'_>) -> Result<Vec<u8>, RasterError> {
    write_png(Vec::new(), pixels)
}
pub fn encode_png_fast(pixels: PixelBuffer<'_>) -> Result<Vec<u8>, RasterError> {
    write_png_fast(Vec::new(), pixels)
}

/// Compresses one RGBA8 TIFF strip using TIFF horizontal differencing
/// (Predictor 2) and Adobe Deflate (`zlib-rs` fast level, Compression 8).
pub fn encode_tiff_rgba_strip_deflate(
    width: usize,
    height: usize,
    rgba: &[u8],
) -> Result<Vec<u8>, RasterError> {
    encode_tiff_strip_deflate(width, height, 4, false, rgba)
}

/// Deflates packed TIFF rows. Byte-aligned samples use horizontal differencing;
/// packed one-bit samples must not use a byte predictor.
pub fn encode_tiff_strip_deflate(
    width: usize,
    height: usize,
    samples: usize,
    bitonal: bool,
    data: &[u8],
) -> Result<Vec<u8>, RasterError> {
    if width == 0 || height == 0 || !(1..=4).contains(&samples) || (bitonal && samples != 1) {
        return Err(RasterError::invalid(
            "Invalid TIFF strip dimensions or samples",
        ));
    }
    let row_bytes = if bitonal {
        Some(width.div_ceil(8))
    } else {
        width.checked_mul(samples)
    }
    .ok_or_else(|| RasterError::invalid("TIFF strip row overflow"))?;
    let expected_len = row_bytes
        .checked_mul(height)
        .ok_or_else(|| RasterError::invalid("TIFF strip payload length overflow"))?;
    if data.len() != expected_len {
        return Err(RasterError::invalid(
            "TIFF strip payload length does not match dimensions",
        ));
    }
    let mut predicted_row = Vec::new();
    predicted_row
        .try_reserve_exact(row_bytes)
        .map_err(|_| RasterError::too_large("Unable to allocate TIFF strip row buffer"))?;
    predicted_row.resize(row_bytes, 0);

    let initial_compressed_cap = (expected_len / 4).clamp(256, 4 * 1024 * 1024);
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(initial_compressed_cap),
        Compression::fast(),
    );
    for row in data.chunks_exact(row_bytes) {
        if bitonal {
            encoder.write_all(row)?;
        } else {
            predicted_row[..samples].copy_from_slice(&row[..samples]);
            filter_up_row(
                &mut predicted_row[samples..],
                &row[samples..],
                &row[..row_bytes - samples],
            );
            encoder.write_all(&predicted_row)?;
        }
    }
    Ok(encoder.finish()?)
}

/// Expands one previously encoded strip for widening a page's sample layout.
pub fn inflate_tiff_strip(
    strip: &[u8],
    row_bytes: usize,
    rows: usize,
    samples: usize,
    bitonal: bool,
) -> Result<Vec<u8>, RasterError> {
    let length = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| RasterError::invalid("TIFF strip length overflow"))?;
    let mut data = vec![0; length];
    let mut decoder = ZlibDecoder::new(strip);
    decoder.read_exact(&mut data)?;
    if decoder.read(&mut [0])? != 0 {
        return Err(RasterError::invalid("Unexpected TIFF strip length"));
    }
    if !bitonal {
        for row in data.chunks_exact_mut(row_bytes) {
            for i in samples..row_bytes {
                row[i] = row[i].wrapping_add(row[i - samples]);
            }
        }
    }
    Ok(data)
}
pub fn decode_p4(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> Result<GrayImage, RasterError> {
    if bytes.get(..3) != Some(b"P4\n") {
        return Err(RasterError::invalid("Invalid PBM P4 signature"));
    }
    let dimensions_end = bytes[3..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| offset + 3)
        .ok_or_else(|| RasterError::invalid("Truncated PBM P4 header"))?;
    let dimensions = std::str::from_utf8(&bytes[3..dimensions_end])
        .map_err(|_| RasterError::invalid("Invalid PBM P4 dimensions"))?
        .split_ascii_whitespace()
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| RasterError::invalid("Invalid PBM P4 dimensions"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if dimensions.len() != 2 {
        return Err(RasterError::invalid("Invalid PBM P4 dimensions"));
    }
    let (width, height) = (dimensions[0], dimensions[1]);
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("Invalid PBM P4 dimensions"));
    }
    if width > max_dimension as usize
        || height > max_dimension as usize
        || (width as u64).saturating_mul(height as u64) > max_pixels
    {
        return Err(RasterError::too_large(format!(
            "PBM P4 dimensions exceed guardrails: {width}x{height}"
        )));
    }
    let row_stride = width.div_ceil(8);
    let bitmap = bytes
        .get(dimensions_end + 1..)
        .ok_or_else(|| RasterError::invalid("Truncated PBM P4 payload"))?;
    if bitmap.len() != row_stride.saturating_mul(height) {
        return Err(RasterError::invalid("PBM P4 payload length mismatch"));
    }
    let mut image = GrayImage::new(width, height, 255);
    let full_bytes = width / 8;
    let tail_bits = width % 8;
    for (y, src_row) in bitmap.chunks_exact(row_stride).enumerate() {
        let dst_row = image.row_mut(y);
        for (dst_chunk, &byte) in dst_row[..full_bytes * 8]
            .chunks_exact_mut(8)
            .zip(&src_row[..full_bytes])
        {
            dst_chunk.copy_from_slice(&UNPACK_LUT[usize::from(byte)]);
        }
        if tail_bits != 0 {
            let unpacked = &UNPACK_LUT[usize::from(src_row[full_bytes])];
            dst_row[full_bytes * 8..].copy_from_slice(&unpacked[..tail_bits]);
        }
    }
    Ok(image)
}
/// Writes packed bits straight out: `BinaryImage` and PBM P4 are both MSB-first
/// with one as black, so a row is a byte-order shuffle of its words rather than a
/// per-pixel decision.
pub fn encode_p4_bilevel(image: &BinaryImage) -> Result<Vec<u8>, RasterError> {
    let (mut bytes, row_stride) = start_p4(image.width(), image.height())?;
    let words_per_line = image.words_per_line();
    let tail_bits = image.width() % 8;
    for row in image.words().chunks_exact(words_per_line) {
        let row_start = bytes.len();
        for word in row {
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        bytes.truncate(row_start + row_stride);
        if tail_bits != 0 {
            let last = bytes.len() - 1;
            bytes[last] &= u8::MAX << (8 - tail_bits);
        }
    }
    Ok(bytes)
}
const UNPACK_LUT: [[u8; 8]; 256] = {
    let mut table = [[255u8; 8]; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let mut bit = 0usize;
        while bit < 8 {
            if (byte & (0x80 >> bit)) != 0 {
                table[byte][bit] = 0;
            }
            bit += 1;
        }
        byte += 1;
    }
    table
};

pub fn encode_p4(image: &GrayImage) -> Result<Vec<u8>, RasterError> {
    let (mut bytes, row_stride) = start_p4(image.width(), image.height())?;
    let full_bytes = image.width() / 8;
    for y in 0..image.height() {
        let row_start = bytes.len();
        bytes.resize(row_start + row_stride, 0);
        let dst_row = &mut bytes[row_start..row_start + row_stride];
        let src_row = image.row(y);
        #[cfg_attr(
            not(any(target_arch = "aarch64", target_arch = "x86_64")),
            allow(unused_mut)
        )]
        let mut byte_idx = 0usize;

        #[cfg(target_arch = "aarch64")]
        {
            use core::arch::aarch64::*;
            const BIT_WEIGHTS: [u8; 16] =
                [128, 64, 32, 16, 8, 4, 2, 1, 128, 64, 32, 16, 8, 4, 2, 1];
            let simd_pairs = full_bytes / 2;
            if simd_pairs > 0 {
                // SAFETY: NEON is baseline on aarch64 and `simd_pairs * 16 <= src_row.len()`,
                // `simd_pairs * 2 <= dst_row.len()`.
                unsafe {
                    let ones = vdupq_n_u8(1);
                    let mask_fe = vdupq_n_u8(0xFE);
                    let weights = vld1q_u8(BIT_WEIGHTS.as_ptr());
                    let src_ptr = src_row.as_ptr();
                    let dst_ptr = dst_row.as_mut_ptr();
                    for pair in 0..simd_pairs {
                        let x = pair * 16;
                        let v = vld1q_u8(src_ptr.add(x));
                        let bad = vandq_u8(vaddq_u8(v, ones), mask_fe);
                        if vmaxvq_u8(bad) != 0 {
                            for bit in 0..16 {
                                let value = src_row[x + bit];
                                if value != 0 && value != 255 {
                                    return Err(RasterError::invalid(format!(
                                        "PBM P4 source contains non-binary sample {value} at ({}, {y})",
                                        x + bit
                                    )));
                                }
                            }
                        }
                        let w = vandq_u8(vmvnq_u8(v), weights);
                        let s1 = vpaddq_u8(w, w);
                        let s2 = vpaddq_u8(s1, s1);
                        let s3 = vpaddq_u8(s2, s2);
                        *dst_ptr.add(pair * 2) = vgetq_lane_u8::<0>(s3);
                        *dst_ptr.add(pair * 2 + 1) = vgetq_lane_u8::<1>(s3);
                    }
                }
                byte_idx = simd_pairs * 2;
            }
        }

        #[cfg(target_arch = "x86_64")]
        {
            use core::arch::x86_64::*;
            let simd_pairs = full_bytes / 2;
            if simd_pairs > 0 {
                // SAFETY: SSE2 is baseline on x86_64 and `simd_pairs * 16 <= src_row.len()`,
                // `simd_pairs * 2 <= dst_row.len()`.
                unsafe {
                    let ones = _mm_set1_epi8(1);
                    let mask_fe = _mm_set1_epi8(0xFEu8 as i8);
                    let zero = _mm_setzero_si128();
                    let src_ptr = src_row.as_ptr();
                    let dst_ptr = dst_row.as_mut_ptr();
                    for pair in 0..simd_pairs {
                        let x = pair * 16;
                        let v = _mm_loadu_si128(src_ptr.add(x).cast());
                        let bad = _mm_and_si128(_mm_add_epi8(v, ones), mask_fe);
                        if _mm_movemask_epi8(_mm_cmpeq_epi8(bad, zero)) != 0xFFFF {
                            for bit in 0..16 {
                                let value = src_row[x + bit];
                                if value != 0 && value != 255 {
                                    return Err(RasterError::invalid(format!(
                                        "PBM P4 source contains non-binary sample {value} at ({}, {y})",
                                        x + bit
                                    )));
                                }
                            }
                        }
                        let inv = !(_mm_movemask_epi8(v) as u16);
                        *dst_ptr.add(pair * 2) = (inv as u8).reverse_bits();
                        *dst_ptr.add(pair * 2 + 1) = ((inv >> 8) as u8).reverse_bits();
                    }
                }
                byte_idx = simd_pairs * 2;
            }
        }

        let mut chunks = src_row[byte_idx * 8..].chunks_exact(8);
        for (offset, (chunk, dst_byte)) in chunks
            .by_ref()
            .zip(&mut dst_row[byte_idx..full_bytes])
            .enumerate()
        {
            let chunk_idx = byte_idx + offset;
            // A u8 sample is 0 or 255 iff (sample.wrapping_add(1) & 0xFE) == 0.
            let invalid = (chunk[0].wrapping_add(1)
                | chunk[1].wrapping_add(1)
                | chunk[2].wrapping_add(1)
                | chunk[3].wrapping_add(1)
                | chunk[4].wrapping_add(1)
                | chunk[5].wrapping_add(1)
                | chunk[6].wrapping_add(1)
                | chunk[7].wrapping_add(1))
                & 0xFE;
            if invalid != 0 {
                for (bit, &value) in chunk.iter().enumerate() {
                    if value != 0 && value != 255 {
                        let x = chunk_idx * 8 + bit;
                        return Err(RasterError::invalid(format!(
                            "PBM P4 source contains non-binary sample {value} at ({x}, {y})"
                        )));
                    }
                }
            }
            *dst_byte = ((!chunk[0]) & 0x80)
                | ((!chunk[1]) & 0x40)
                | ((!chunk[2]) & 0x20)
                | ((!chunk[3]) & 0x10)
                | ((!chunk[4]) & 0x08)
                | ((!chunk[5]) & 0x04)
                | ((!chunk[6]) & 0x02)
                | ((!chunk[7]) & 0x01);
        }
        let remainder = chunks.remainder();
        if !remainder.is_empty() {
            let mut tail_byte = 0u8;
            let base_x = full_bytes * 8;
            for (bit, &pixel) in remainder.iter().enumerate() {
                match pixel {
                    0 => tail_byte |= 0x80 >> bit,
                    255 => {}
                    value => {
                        return Err(RasterError::invalid(format!(
                            "PBM P4 source contains non-binary sample {value} at ({}, {y})",
                            base_x + bit
                        )));
                    }
                }
            }
            dst_row[full_bytes] = tail_byte;
        }
    }
    Ok(bytes)
}
fn start_p4(width: usize, height: usize) -> Result<(Vec<u8>, usize), RasterError> {
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("PBM P4 dimensions must be positive"));
    }
    let row_stride = width
        .checked_add(7)
        .ok_or_else(|| RasterError::invalid("PBM P4 row stride overflow"))?
        / 8;
    let bitmap_len = row_stride
        .checked_mul(height)
        .ok_or_else(|| RasterError::invalid("PBM P4 payload size overflow"))?;
    let header = format!("P4\n{width} {height}\n");
    let mut bytes = Vec::with_capacity(header.len().saturating_add(bitmap_len));
    bytes.extend_from_slice(header.as_bytes());
    Ok((bytes, row_stride))
}
const PPM_SIGNATURE: &[u8; 2] = b"P6";

struct PpmHeader {
    width: usize,
    height: usize,
    max_value: u32,
}

pub fn read_ppm_dimensions<R: Read>(
    mut reader: R,
    limits: DecodeLimits,
) -> Result<(usize, usize), RasterError> {
    let header = parse_ppm_header(&mut reader, limits)?;
    Ok((header.width, header.height))
}

pub fn decode_ppm<R: Read>(
    mut reader: R,
    limits: DecodeLimits,
) -> Result<DecodedRaster, RasterError> {
    let mut pixels = PpmPixels::read(&mut reader, limits)?;
    let (width, height, max_value) = (pixels.width, pixels.height, pixels.max_value);
    if max_value != 255 {
        let lut: [u8; 256] =
            std::array::from_fn(|sample| scale_ppm_sample(sample as u8, max_value));
        for byte in &mut pixels.data {
            *byte = lut[usize::from(*byte)];
        }
    }
    let mut gray = GrayImage::new(width, height, 255);
    for (y, rgb_row) in pixels.data.chunks_exact(pixels.row_bytes).enumerate() {
        luma_rgb_slice(gray.row_mut(y), rgb_row);
    }
    let rgb = RgbImage::from_vec(width, height, pixels.data)
        .expect("validated PPM P6 payload matches RGB dimensions");
    Ok(DecodedRaster { gray, rgb })
}
/// Decodes the same gray plane as `decode_ppm(..).gray` without allocating the
/// colour plane the bilevel and grayscale lanes discard.
pub fn decode_ppm_gray<R: Read>(
    mut reader: R,
    limits: DecodeLimits,
) -> Result<GrayImage, RasterError> {
    let header = parse_ppm_header(&mut reader, limits)?;
    let row_bytes = header
        .width
        .checked_mul(3)
        .ok_or_else(|| RasterError::invalid("PPM P6 row overflow"))?;
    let _expected = row_bytes
        .checked_mul(header.height)
        .ok_or_else(|| RasterError::invalid("PPM P6 payload size overflow"))?;
    let lut = (header.max_value != 255).then(|| {
        std::array::from_fn::<u8, 256, _>(|s| scale_ppm_sample(s as u8, header.max_value))
    });
    let mut row = Vec::new();
    row.try_reserve_exact(row_bytes)
        .map_err(|_| RasterError::invalid("Unable to reserve PPM P6 row buffer"))?;
    row.resize(row_bytes, 0);
    let mut gray = GrayImage::new(header.width, header.height, 255);
    for y in 0..header.height {
        reader.read_exact(&mut row).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                RasterError::invalid("Truncated PPM P6 payload")
            } else {
                error.into()
            }
        })?;
        let gray_row = gray.row_mut(y);
        match &lut {
            None => {
                luma_rgb_slice(gray_row, &row);
            }
            Some(lut) => {
                for (target, pixel) in gray_row.iter_mut().zip(row.chunks_exact(3)) {
                    *target = luma(&[
                        lut[usize::from(pixel[0])],
                        lut[usize::from(pixel[1])],
                        lut[usize::from(pixel[2])],
                    ]);
                }
            }
        }
    }
    if read_ppm_byte(&mut reader)?.is_some() {
        return Err(RasterError::invalid("PPM P6 payload has trailing bytes"));
    }
    Ok(gray)
}
/// Decodes an in-memory PPM P6 slice directly to gray without per-row reader copies.
pub fn decode_ppm_gray_slice(bytes: &[u8], limits: DecodeLimits) -> Result<GrayImage, RasterError> {
    let Some((width, height, rgb)) = parse_ppm_p6_255_slice(bytes, limits) else {
        return decode_ppm_gray(bytes, limits);
    };
    let mut gray = Vec::new();
    let pixels = width * height;
    gray.try_reserve_exact(pixels)
        .map_err(|_| RasterError::invalid("Unable to reserve PPM P6 gray buffer"))?;
    gray.resize(pixels, 0);
    luma_rgb_slice(&mut gray, rgb);
    Ok(GrayImage::from_vec(width, height, width, gray)
        .expect("validated PPM P6 payload matches gray dimensions"))
}

fn parse_ppm_p6_255_slice(bytes: &[u8], limits: DecodeLimits) -> Option<(usize, usize, &[u8])> {
    if bytes.len() < 9 || !bytes.starts_with(PPM_SIGNATURE) || !bytes[2].is_ascii_whitespace() {
        return None;
    }
    let mut pos = 2usize;
    let skip_ws_and_comments = |pos: &mut usize| {
        while *pos < bytes.len() {
            match bytes[*pos] {
                b if b.is_ascii_whitespace() => *pos += 1,
                b'#' => {
                    while *pos < bytes.len() && bytes[*pos] != b'\n' {
                        *pos += 1;
                    }
                }
                _ => break,
            }
        }
    };
    let read_u32 = |pos: &mut usize| -> Option<u32> {
        skip_ws_and_comments(pos);
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*pos]).ok()?.parse().ok()
    };
    let width = read_u32(&mut pos)?;
    let height = read_u32(&mut pos)?;
    let max_value = read_u32(&mut pos)?;
    if width == 0
        || height == 0
        || max_value != 255
        || width > limits.max_dimension
        || height > limits.max_dimension
        || u64::from(width).checked_mul(u64::from(height))? > limits.max_pixels
        || !bytes.get(pos).is_some_and(u8::is_ascii_whitespace)
    {
        return None;
    }
    pos += 1;
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let expected = w.checked_mul(h)?.checked_mul(3)?;
    let rgb = &bytes[pos..];
    (rgb.len() == expected).then_some((w, h, rgb))
}
/// The validated PPM P6 payload for full RGB+gray decode.
struct PpmPixels {
    width: usize,
    height: usize,
    max_value: u32,
    row_bytes: usize,
    data: Vec<u8>,
}
impl PpmPixels {
    fn read<R: Read>(reader: &mut R, limits: DecodeLimits) -> Result<Self, RasterError> {
        let header = parse_ppm_header(reader, limits)?;
        let row_bytes = header
            .width
            .checked_mul(3)
            .ok_or_else(|| RasterError::invalid("PPM P6 row overflow"))?;
        let expected = row_bytes
            .checked_mul(header.height)
            .ok_or_else(|| RasterError::invalid("PPM P6 payload size overflow"))?;
        let mut data = Vec::new();
        data.try_reserve_exact(expected)
            .map_err(|_| RasterError::invalid("Unable to reserve PPM P6 image data"))?;
        data.resize(expected, 0);
        reader.read_exact(&mut data).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                RasterError::invalid("Truncated PPM P6 payload")
            } else {
                error.into()
            }
        })?;
        if read_ppm_byte(reader)?.is_some() {
            return Err(RasterError::invalid("PPM P6 payload has trailing bytes"));
        }
        Ok(Self {
            width: header.width,
            height: header.height,
            max_value: header.max_value,
            row_bytes,
            data,
        })
    }
}
fn scale_ppm_sample(sample: u8, max_value: u32) -> u8 {
    if max_value == 255 {
        sample
    } else {
        let clamped = u32::from(sample).min(max_value);
        ((clamped * 255 + max_value / 2) / max_value) as u8
    }
}

fn parse_ppm_header<R: Read>(
    reader: &mut R,
    limits: DecodeLimits,
) -> Result<PpmHeader, RasterError> {
    let mut magic = [0u8; 2];
    reader.read_exact(&mut magic).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            RasterError::invalid("Invalid PPM P6 signature")
        } else {
            error.into()
        }
    })?;
    if &magic != PPM_SIGNATURE {
        return Err(RasterError::invalid("Invalid PPM P6 signature"));
    }
    let width = read_ppm_number(reader, "width")?;
    let height = read_ppm_number(reader, "height")?;
    let max_value = read_ppm_number(reader, "max value")?;
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("Invalid PPM P6 dimensions"));
    }
    if width > u64::from(limits.max_dimension)
        || height > u64::from(limits.max_dimension)
        || width.saturating_mul(height) > limits.max_pixels
    {
        return Err(RasterError::too_large(format!(
            "PPM P6 dimensions exceed guardrails: {width}x{height}"
        )));
    }
    if max_value == 0 || max_value > 255 {
        return Err(RasterError::invalid(format!(
            "Unsupported PPM P6 max value {max_value}: only 8-bit samples are supported"
        )));
    }
    Ok(PpmHeader {
        width: width as usize,
        height: height as usize,
        max_value: max_value as u32,
    })
}

/// Reads one whitespace-terminated decimal header token, skipping leading
/// whitespace and `#` comments. The terminating whitespace byte is consumed, so
/// after the max-value token the reader is positioned exactly at the payload.
fn read_ppm_number<R: Read>(reader: &mut R, label: &str) -> Result<u64, RasterError> {
    let truncated = || RasterError::invalid(format!("Truncated PPM P6 header before its {label}"));
    let mut byte = loop {
        match read_ppm_byte(reader)?.ok_or_else(truncated)? {
            b'#' => loop {
                match read_ppm_byte(reader)?.ok_or_else(truncated)? {
                    b'\n' => break,
                    _ => continue,
                }
            },
            candidate if candidate.is_ascii_whitespace() => continue,
            candidate => break candidate,
        }
    };
    let mut value = 0u64;
    let mut digits = 0usize;
    loop {
        if !byte.is_ascii_digit() || digits >= 9 {
            return Err(RasterError::invalid(format!("Invalid PPM P6 {label}")));
        }
        value = value * 10 + u64::from(byte - b'0');
        digits += 1;
        match read_ppm_byte(reader)?.ok_or_else(truncated)? {
            candidate if candidate.is_ascii_whitespace() => return Ok(value),
            candidate => byte = candidate,
        }
    }
}

fn read_ppm_byte<R: Read>(reader: &mut R) -> Result<Option<u8>, RasterError> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

#[derive(Clone, Copy)]
enum WalkMode {
    Dimensions(DecodeLimits),
    Metadata(PassthroughLimits),
    Passthrough(PassthroughLimits),
    PassthroughOrMetadata(PassthroughLimits),
    Decode(DecodeLimits),
}
#[derive(Clone, Copy)]
struct PngHeader {
    width: u32,
    height: u32,
    color_type: PngColorType,
    bit_depth: u8,
    interlace_method: u8,
    ihdr: [u8; 13],
}
/// Adam7 passes as (first column, first row, column step, row step).
const ADAM7_PASSES: [(u32, u32, u32, u32); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

impl PngHeader {
    fn can_embed_idat(self, transparency: Option<PngTransparencyKey>) -> bool {
        self.bit_depth == 8
            && self.interlace_method == 0
            && matches!(self.color_type, PngColorType::Gray8 | PngColorType::Rgb8)
            && transparency.is_none()
    }

    /// Filtered image data length: one filter byte and the packed samples of
    /// every row, and with Adam7 the rows of every nonempty pass.
    fn expected_data_len(self) -> Result<usize, RasterError> {
        let bits_per_pixel = self
            .color_type
            .channels()
            .checked_mul(self.bit_depth as usize)
            .ok_or_else(|| RasterError::invalid("Invalid PNG bits per pixel"))?;
        let filtered_len = |width: u32, height: u32| {
            (width as usize)
                .checked_mul(bits_per_pixel)
                .and_then(|value| value.checked_add(7))
                .map(|value| value / 8 + 1)
                .and_then(|row| row.checked_mul(height as usize))
                .ok_or_else(|| RasterError::invalid("Invalid PNG image data length"))
        };
        if self.interlace_method == 0 {
            return filtered_len(self.width, self.height);
        }
        let pass_extent =
            |size: u32, start: u32, step: u32| size.saturating_sub(start).div_ceil(step);
        ADAM7_PASSES
            .iter()
            .try_fold(0usize, |total, &(x0, y0, dx, dy)| {
                let (width, height) = (
                    pass_extent(self.width, x0, dx),
                    pass_extent(self.height, y0, dy),
                );
                let pass = if width == 0 || height == 0 {
                    0
                } else {
                    filtered_len(width, height)?
                };
                total
                    .checked_add(pass)
                    .ok_or_else(|| RasterError::invalid("Invalid PNG image data length"))
            })
    }

    /// The most compressed data an image may have. Valid files can be larger than their pixels:
    /// noise by 0.2 %, and a writer that ends or flushes a block at every row adds a cost per row
    /// that outweighs the few pixels of a narrow image. The data is held beside the pixels, so it
    /// may take as much memory as they do, twice over, and a bounded amount for its rows.
    fn max_compressed_len(self) -> Result<usize, RasterError> {
        /// The header of a stored block and the empty block of a flush, each padded to a byte.
        const ROW_FRAMING: usize = 5 + 5;
        const MAX_FRAMING: usize = 64 * 1024 * 1024;
        // The seven passes of Adam7 have at most twice the rows of the image.
        let passes = if self.interlace_method == 0 { 1 } else { 2 };
        let framing = (self.height as usize)
            .saturating_mul(passes * ROW_FRAMING)
            .min(MAX_FRAMING);
        self.expected_data_len()?
            .checked_mul(2)
            .and_then(|value| value.checked_add(framing + 64 * 1024))
            .ok_or_else(|| RasterError::invalid("Invalid PNG compressed image data limit"))
    }
}
struct WalkedPng {
    header: PngHeader,
    density: Option<PngDensity>,
    idat: Vec<u8>,
    icc_profile: Option<Vec<u8>>,
    exif_metadata: Option<Vec<u8>>,
    palette: Option<Vec<u8>>,
    /// Raw tRNS chunk, kept so the png crate expands keys at source depth.
    trns: Option<Vec<u8>>,
    transparency: Option<PngTransparencyKey>,
}
impl WalkedPng {
    fn into_metadata(self) -> PngMetadata {
        PngMetadata {
            idat_passthrough: self.header.can_embed_idat(self.transparency),
            width: self.header.width,
            height: self.header.height,
            color_type: self.header.color_type,
            density: self.density,
            icc_profile: self.icc_profile,
            exif_metadata: self.exif_metadata,
            transparency: self.transparency,
        }
    }

    fn reconstruct_for_decode(&self) -> Result<Vec<u8>, RasterError> {
        let mut png = PNG_SIGNATURE.to_vec();
        append_png_chunk(&mut png, b"IHDR", &self.header.ihdr)?;
        if let Some(palette) = &self.palette {
            append_png_chunk(&mut png, b"PLTE", palette)?;
        }
        if let Some(trns) = &self.trns {
            append_png_chunk(&mut png, b"tRNS", trns)?;
        }
        append_png_chunk(&mut png, b"IDAT", &self.idat)?;
        append_png_chunk(&mut png, b"IEND", &[])?;
        Ok(png)
    }
}
fn walk_chunks<R: Read>(mut reader: R, mode: WalkMode) -> Result<WalkedPng, RasterError> {
    let mut signature = [0u8; 8];
    reader.read_exact(&mut signature)?;
    if &signature != PNG_SIGNATURE {
        return Err(RasterError::invalid("Invalid PNG signature"));
    }
    let mut header = None;
    let mut density = None;
    let mut idat = Vec::new();
    let mut idat_len = 0usize;
    let mut icc_profile = None;
    let mut exif_metadata = None;
    let mut palette = None;
    let mut trns = None;
    let mut indexed_transparency_seen = false;
    let mut transparency = None;
    loop {
        let mut chunk_header = [0u8; 8];
        reader.read_exact(&mut chunk_header)?;
        let length = u32::from_be_bytes([
            chunk_header[0],
            chunk_header[1],
            chunk_header[2],
            chunk_header[3],
        ]) as usize;
        let kind = [
            chunk_header[4],
            chunk_header[5],
            chunk_header[6],
            chunk_header[7],
        ];
        let mut hasher = Hasher::new();
        hasher.update(&kind);

        match &kind {
            b"IHDR" => {
                if length != 13 || header.is_some() {
                    return Err(RasterError::invalid("Invalid PNG IHDR"));
                }
                let mut data = [0u8; 13];
                read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                header = Some(parse_header(&data, mode)?);
            }
            b"pHYs" if length == 9 => {
                let mut data = [0u8; 9];
                read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                if matches!(
                    mode,
                    WalkMode::Passthrough(_)
                        | WalkMode::Metadata(_)
                        | WalkMode::PassthroughOrMetadata(_)
                ) {
                    density = read_phys_density(&data);
                }
            }
            b"PLTE" if matches!(mode, WalkMode::Decode(_)) => {
                if palette.is_some() || length == 0 || length > 768 || !length.is_multiple_of(3) {
                    return Err(RasterError::invalid("Invalid PNG palette"));
                }
                let mut data = vec![0; length];
                read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                palette = Some(data);
            }
            b"tRNS" if matches!(mode, WalkMode::Decode(_)) => {
                if trns.is_some() || length == 0 || length > 256 {
                    return Err(RasterError::invalid("Invalid PNG transparency table"));
                }
                let parsed_header =
                    header.ok_or_else(|| RasterError::invalid("PNG tRNS appeared before IHDR"))?;
                let mut data = vec![0; length];
                read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                transparency = parse_transparency_key(parsed_header, &data)?;
                trns = Some(data);
            }
            b"eXIf"
                if length <= MAX_EXIF_BYTES
                    && exif_metadata.is_none()
                    && matches!(
                        mode,
                        WalkMode::Passthrough(_)
                            | WalkMode::Metadata(_)
                            | WalkMode::PassthroughOrMetadata(_)
                    ) =>
            {
                let mut data = vec![0; length];
                read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                exif_metadata = Some(data);
            }
            b"iCCP"
                if matches!(
                    mode,
                    WalkMode::Passthrough(_)
                        | WalkMode::Metadata(_)
                        | WalkMode::PassthroughOrMetadata(_)
                ) =>
            {
                if icc_profile.is_some() {
                    return Err(RasterError::invalid("Duplicate PNG iCCP profile"));
                }
                let max_icc_profile_bytes = match mode {
                    WalkMode::Passthrough(limits)
                    | WalkMode::Metadata(limits)
                    | WalkMode::PassthroughOrMetadata(limits) => limits.max_icc_profile_bytes,
                    _ => unreachable!(),
                };
                if length > max_icc_profile_bytes {
                    return Err(RasterError::invalid(format!(
                        "PNG compressed ICC profile exceeds the {}-byte safety limit",
                        max_icc_profile_bytes
                    )));
                }
                let mut data = vec![0; length];
                read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                icc_profile = Some(decode_icc_profile(&data, max_icc_profile_bytes)?);
            }
            b"tRNS" => {
                let parsed_header =
                    header.ok_or_else(|| RasterError::invalid("PNG tRNS appeared before IHDR"))?;
                if idat_len != 0 {
                    return Err(RasterError::invalid("PNG tRNS appeared after IDAT"));
                }
                if transparency.is_some()
                    || (matches!(parsed_header.color_type, PngColorType::Indexed)
                        && indexed_transparency_seen)
                {
                    return Err(RasterError::invalid("Duplicate PNG tRNS chunk"));
                }
                if matches!(parsed_header.color_type, PngColorType::Indexed) {
                    if length == 0 || length > 256 {
                        return Err(RasterError::invalid("Invalid PNG transparency table"));
                    }
                    let mut data = vec![0; length];
                    read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                    indexed_transparency_seen = true;
                } else {
                    let expected_length = match parsed_header.color_type {
                        PngColorType::Gray8 => 2,
                        PngColorType::Rgb8 => 6,
                        PngColorType::GrayAlpha8 | PngColorType::Rgba8 => 0,
                        PngColorType::Indexed => unreachable!(),
                    };
                    if length != expected_length {
                        return Err(RasterError::invalid("Invalid PNG tRNS length"));
                    }
                    let mut data = vec![0; length];
                    read_chunk_bytes(&mut reader, &mut data, &mut hasher)?;
                    transparency = parse_transparency_key(parsed_header, &data)?;
                }
            }
            b"IDAT" => {
                let parsed_header =
                    header.ok_or_else(|| RasterError::invalid("PNG IDAT appeared before IHDR"))?;
                let compressed_limit = match mode {
                    WalkMode::Metadata(_)
                    | WalkMode::Passthrough(_)
                    | WalkMode::PassthroughOrMetadata(_) => parsed_header.max_compressed_len()?,
                    WalkMode::Decode(limits) => limits.max_compressed_bytes,
                    WalkMode::Dimensions(_) => {
                        return Err(RasterError::invalid(
                            "PNG IDAT appeared before IHDR admission",
                        ));
                    }
                };
                let end = idat_len
                    .checked_add(length)
                    .ok_or_else(|| RasterError::invalid("PNG compressed payload overflow"))?;
                if end > compressed_limit {
                    return Err(RasterError::invalid(format!(
                        "PNG compressed image data exceeds the {compressed_limit}-byte safety limit"
                    )));
                }
                let skip_idat = match mode {
                    WalkMode::Metadata(_) => true,
                    WalkMode::PassthroughOrMetadata(_) => {
                        !parsed_header.can_embed_idat(transparency)
                    }
                    WalkMode::Passthrough(_) | WalkMode::Decode(_) => false,
                    WalkMode::Dimensions(_) => unreachable!(),
                };
                if skip_idat {
                    skip_chunk_bytes(&mut reader, length, &mut hasher)?;
                } else {
                    if idat.capacity() < end {
                        let next_cap = idat
                            .capacity()
                            .saturating_mul(2)
                            .max(end)
                            .min(compressed_limit);
                        idat.try_reserve_exact(next_cap - idat.len()).map_err(|_| {
                            RasterError::invalid("Unable to reserve PNG image data")
                        })?;
                    }
                    let start = idat.len();
                    idat.resize(end, 0);
                    read_chunk_bytes(&mut reader, &mut idat[start..], &mut hasher)?;
                }
                idat_len = end;
            }
            b"IEND" => {
                if length != 0 {
                    return Err(RasterError::invalid("Invalid PNG IEND length"));
                }
            }
            _ => skip_chunk_bytes(&mut reader, length, &mut hasher)?,
        }
        let mut expected_crc = [0u8; 4];
        reader.read_exact(&mut expected_crc)?;
        if hasher.finalize() != u32::from_be_bytes(expected_crc) {
            return Err(RasterError::invalid("PNG chunk CRC mismatch"));
        }
        let parsed_header = header;
        if matches!(mode, WalkMode::Dimensions(_)) {
            if let Some(header) = parsed_header {
                return Ok(WalkedPng {
                    header,
                    density: None,
                    idat,
                    icc_profile: None,
                    exif_metadata: None,
                    palette: None,
                    trns: None,
                    transparency: None,
                });
            }
        }
        if &kind == b"IEND" {
            let header = parsed_header.ok_or_else(|| RasterError::invalid("Missing PNG IHDR"))?;
            if idat_len == 0 {
                return Err(RasterError::invalid("Missing PNG image data"));
            }
            return Ok(WalkedPng {
                header,
                density,
                idat,
                icc_profile,
                exif_metadata,
                palette,
                trns,
                transparency,
            });
        }
    }
}
fn parse_transparency_key(
    header: PngHeader,
    data: &[u8],
) -> Result<Option<PngTransparencyKey>, RasterError> {
    let sample = |bytes: &[u8]| -> Result<u16, RasterError> {
        let value = u16::from_be_bytes([bytes[0], bytes[1]]);
        if header.bit_depth != 16 && value > u16::from(u8::MAX) {
            return Err(RasterError::invalid(
                "PNG tRNS sample exceeds its bit depth",
            ));
        }
        Ok(value)
    };
    match header.color_type {
        PngColorType::Gray8 => {
            if data.len() != 2 {
                return Err(RasterError::invalid("Invalid PNG grayscale tRNS key"));
            }
            Ok(Some(PngTransparencyKey::Gray(sample(data)?)))
        }
        PngColorType::Rgb8 => {
            if data.len() != 6 {
                return Err(RasterError::invalid("Invalid PNG RGB tRNS key"));
            }
            Ok(Some(PngTransparencyKey::Rgb([
                sample(&data[0..2])?,
                sample(&data[2..4])?,
                sample(&data[4..6])?,
            ])))
        }
        PngColorType::Indexed => Ok(None),
        PngColorType::GrayAlpha8 | PngColorType::Rgba8 => Err(RasterError::invalid(
            "PNG tRNS is not valid for this color type",
        )),
    }
}
fn parse_header(data: &[u8; 13], mode: WalkMode) -> Result<PngHeader, RasterError> {
    let width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let color_type = match data[9] {
        0 => PngColorType::Gray8,
        2 => PngColorType::Rgb8,
        3 => PngColorType::Indexed,
        4 => PngColorType::GrayAlpha8,
        6 => PngColorType::Rgba8,
        value => {
            return Err(RasterError::invalid(format!(
                "Unsupported PNG color type: {value}"
            )));
        }
    };
    let (max_pixels, max_dimension) = match mode {
        WalkMode::Metadata(limits)
        | WalkMode::Passthrough(limits)
        | WalkMode::PassthroughOrMetadata(limits) => (limits.max_pixels, limits.max_dimension),
        WalkMode::Dimensions(limits) | WalkMode::Decode(limits) => {
            (limits.max_pixels, limits.max_dimension)
        }
    };
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("PNG dimensions must be non-zero"));
    }
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(RasterError::too_large(format!(
            "PNG dimensions are too large: {width}x{height} exceeds the {max_pixels} px limit"
        )));
    }
    if width > max_dimension || height > max_dimension {
        return Err(RasterError::too_large(format!(
            "PNG dimensions exceed cleanup guardrails: {width}x{height}"
        )));
    }
    let legal_depth = match data[9] {
        0 => matches!(data[8], 1 | 2 | 4 | 8 | 16),
        3 => matches!(data[8], 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(data[8], 8 | 16),
        _ => false,
    };
    if !legal_depth || data[10] != 0 || data[11] != 0 || data[12] > 1 {
        return Err(RasterError::invalid(
            "Invalid PNG bit depth, compression, filter, or interlace method",
        ));
    }
    Ok(PngHeader {
        width,
        height,
        color_type,
        bit_depth: data[8],
        interlace_method: data[12],
        ihdr: *data,
    })
}
fn read_chunk_bytes<R: Read>(
    reader: &mut R,
    data: &mut [u8],
    hasher: &mut Hasher,
) -> Result<(), RasterError> {
    reader.read_exact(data)?;
    hasher.update(data);
    Ok(())
}

fn append_png_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Result<(), RasterError> {
    let length = u32::try_from(data.len())
        .map_err(|_| RasterError::too_large("PNG chunk exceeds u32 length"))?;
    png.extend_from_slice(&length.to_be_bytes());
    png.extend_from_slice(kind);
    png.extend_from_slice(data);
    let mut hasher = Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    png.extend_from_slice(&hasher.finalize().to_be_bytes());
    Ok(())
}

fn validate_decoded_rows(idat: &[u8], header: PngHeader) -> Result<(), RasterError> {
    if header.interlace_method != 0 {
        return Ok(());
    }
    let bits_per_pixel = header
        .color_type
        .channels()
        .checked_mul(header.bit_depth as usize)
        .ok_or_else(|| RasterError::invalid("Invalid PNG bits per pixel"))?;
    let row_bytes = (header.width as usize)
        .checked_mul(bits_per_pixel)
        .and_then(|value| value.checked_add(7))
        .map(|value| value / 8)
        .ok_or_else(|| RasterError::invalid("Invalid PNG image row length"))?;
    let expected = row_bytes
        .checked_add(1)
        .and_then(|value| value.checked_mul(header.height as usize))
        .ok_or_else(|| RasterError::invalid("Invalid PNG image data length"))?;
    validate_inflated_rows(idat, expected, row_bytes, header.height as usize)
}

fn skip_chunk_bytes<R: Read>(
    reader: &mut R,
    mut length: usize,
    hasher: &mut Hasher,
) -> Result<(), RasterError> {
    let mut buffer = [0u8; 8192];
    while length > 0 {
        let count = length.min(buffer.len());
        read_chunk_bytes(reader, &mut buffer[..count], hasher)?;
        length -= count;
    }
    Ok(())
}
fn decode_icc_profile(data: &[u8], limit: usize) -> Result<Vec<u8>, RasterError> {
    let name_end = data
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| RasterError::invalid("Invalid PNG iCCP profile name"))?;
    if name_end == 0 || name_end > 79 || data.get(name_end + 1) != Some(&0) {
        return Err(RasterError::invalid("Invalid PNG iCCP profile header"));
    }
    let compressed = data
        .get(name_end + 2..)
        .ok_or_else(|| RasterError::invalid("Invalid PNG iCCP payload"))?;
    let mut profile = Vec::new();
    ZlibDecoder::new(compressed)
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut profile)?;
    if profile.len() > limit {
        return Err(RasterError::invalid(format!(
            "PNG ICC profile exceeds the {limit}-byte safety limit"
        )));
    }
    Ok(profile)
}
fn validate_inflated_rows(
    idat: &[u8],
    expected: usize,
    row_bytes: usize,
    height: usize,
) -> Result<(), RasterError> {
    let mut decoder = ZlibDecoder::new(idat);
    let mut buffer = vec![0u8; expected.saturating_add(1).clamp(1, 262_144)];
    let mut decoded = 0usize;
    let row_length = row_bytes
        .checked_add(1)
        .ok_or_else(|| RasterError::invalid("PNG row length overflow"))?;
    let expected_rows = row_length
        .checked_mul(height)
        .ok_or_else(|| RasterError::invalid("PNG scanline length overflow"))?;
    // Only a scanline's first byte is its filter type, so step from one to
    // the next instead of testing the row position of every inflated byte.
    let mut next_filter = 0usize;
    loop {
        let count = expected
            .saturating_sub(decoded)
            .saturating_add(1)
            .min(buffer.len());
        let read = decoder.read(&mut buffer[..count])?;
        if read == 0 {
            break;
        }
        let end = decoded
            .checked_add(read)
            .ok_or_else(|| RasterError::invalid("PNG image data length overflow"))?;
        while next_filter < end {
            let byte = buffer[next_filter - decoded];
            if byte > 4 {
                return Err(RasterError::invalid(format!(
                    "Unsupported PNG filter: {byte}"
                )));
            }
            next_filter = next_filter
                .checked_add(row_length)
                .ok_or_else(|| RasterError::invalid("PNG row position overflow"))?;
        }
        decoded = end;
        if decoded > expected {
            return Err(RasterError::invalid(format!(
                "PNG image data is longer than expected: expected {expected} bytes"
            )));
        }
    }
    if decoded != expected {
        return Err(RasterError::invalid(format!(
            "PNG image data length mismatch: expected {expected} bytes, got {decoded}"
        )));
    }
    if decoded != expected_rows {
        return Err(RasterError::invalid("PNG scanline length mismatch"));
    }
    Ok(())
}
fn read_phys_density(data: &[u8; 9]) -> Option<PngDensity> {
    let x = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let y = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    if data[8] == 1 && x > 0 && y > 0 {
        let x_dpi = (f64::from(x) * METERS_PER_INCH).round();
        let y_dpi = (f64::from(y) * METERS_PER_INCH).round();
        if x_dpi.is_finite() && y_dpi.is_finite() && x_dpi >= 1.0 && y_dpi >= 1.0 {
            Some(PngDensity {
                x_dpi: x_dpi as u32,
                y_dpi: y_dpi as u32,
            })
        } else {
            None
        }
    } else {
        None
    }
}
fn write_chunk<W: Write>(writer: &mut W, kind: &[u8; 4], data: &[u8]) -> Result<(), RasterError> {
    let length =
        u32::try_from(data.len()).map_err(|_| RasterError::invalid("PNG chunk exceeds u32"))?;
    writer.write_all(&length.to_be_bytes())?;
    writer.write_all(kind)?;
    writer.write_all(data)?;
    let mut hasher = Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    writer.write_all(&hasher.finalize().to_be_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfilter_matches_reference_across_all_png_filters() {
        fn ref_paeth(left: u8, up: u8, upper_left: u8) -> u8 {
            let a = i32::from(left);
            let b = i32::from(up);
            let c = i32::from(upper_left);
            let p = a + b - c;
            let pa = (p - a).abs();
            let pb = (p - b).abs();
            let pc = (p - c).abs();
            if pa <= pb && pa <= pc {
                left
            } else if pb <= pc {
                up
            } else {
                upper_left
            }
        }

        fn ref_unfilter(row: &mut [u8], previous: &[u8], channels: usize, filter: u8) {
            for index in 0..row.len() {
                let prior = index.checked_sub(channels);
                let left = prior.map_or(0, |i| row[i]);
                let up = previous[index];
                let ul = prior.map_or(0, |i| previous[i]);
                row[index] = row[index].wrapping_add(match filter {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                    4 => ref_paeth(left, up, ul),
                    _ => unreachable!(),
                });
            }
        }

        // Verify scalar Paeth on dense grid including every boundary & tie value.
        let samples = [0u8, 1, 2, 3, 63, 64, 127, 128, 129, 191, 253, 254, 255];
        for &a in &samples {
            for &b in &samples {
                for &c in &samples {
                    assert_eq!(
                        unfilter::paeth_scalar(a, b, c),
                        ref_paeth(a, b, c),
                        "paeth({a}, {b}, {c})"
                    );
                }
            }
        }

        // Verify every filter (0..=4), every bpp (1, 2, 3, 4, 6, 8), every edge length,
        // and both odd-aligned (offset 1, matching PNG scanlines) and even-aligned slices.
        let lengths = [
            0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 15, 16, 17, 23, 24, 25, 31, 32, 33, 47,
            48, 63, 64, 65, 97, 127, 128, 129,
        ];
        for &len in &lengths {
            let patterns: [(Vec<u8>, Vec<u8>); 3] = [
                (
                    (0..len).map(|i| ((i * 53 + 13) & 0xFF) as u8).collect(),
                    (0..len).map(|i| ((i * 29 + 7) & 0xFF) as u8).collect(),
                ),
                (vec![0xFF; len], vec![0xFF; len]),
                (
                    (0..len)
                        .map(|i| if i % 2 == 0 { 0x00 } else { 0xFF })
                        .collect(),
                    (0..len)
                        .map(|i| if i % 3 == 0 { 0xFF } else { 0x00 })
                        .collect(),
                ),
            ];
            for (pat_idx, (raw, previous)) in patterns.iter().enumerate() {
                for channels in [1usize, 2, 3, 4, 6, 8] {
                    for filter in 0u8..=4 {
                        // Test with a 1-byte leading prefix (odd alignment, like PNG scanlines).
                        let mut actual_buf = Vec::with_capacity(len + 1);
                        actual_buf.push(filter);
                        actual_buf.extend_from_slice(raw);
                        let mut prev_buf = Vec::with_capacity(len + 1);
                        prev_buf.push(0);
                        prev_buf.extend_from_slice(previous);
                        let mut expected = raw.clone();

                        unfilter(&mut actual_buf[1..], &prev_buf[1..], channels, filter).unwrap();
                        ref_unfilter(&mut expected, previous, channels, filter);
                        assert_eq!(
                            &actual_buf[1..],
                            expected.as_slice(),
                            "len={len} pat={pat_idx} channels={channels} filter={filter}"
                        );
                    }
                    let mut bad = raw.clone();
                    assert!(unfilter(&mut bad, previous, channels, 5).is_err());
                    assert!(unfilter(&mut bad, previous, channels, 255).is_err());
                }

                // Also verify SIMD filter_up_row matches wrapping_sub across all edge lengths.
                let mut filtered = vec![0u8; len];
                filter_up_row(&mut filtered, raw, previous);
                let expected_up: Vec<u8> = raw
                    .iter()
                    .zip(previous.iter())
                    .map(|(&c, &p)| c.wrapping_sub(p))
                    .collect();
                assert_eq!(
                    filtered, expected_up,
                    "filter_up_row len={len} pat={pat_idx}"
                );
            }
        }
    }

    #[test]
    fn simd_luma_and_gray_expansion_match_scalar_across_edge_lengths() {
        for pixels in [0usize, 1, 2, 3, 4, 7, 15, 16, 17, 31, 32, 33, 65] {
            let rgb: Vec<u8> = (0..pixels * 3)
                .map(|i| ((i * 73 + 19) & 0xFF) as u8)
                .collect();
            let mut actual = vec![0u8; pixels];
            luma_rgb_slice(&mut actual, &rgb);
            let expected: Vec<u8> = rgb
                .chunks_exact(3)
                .map(|p| {
                    ((u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29 + 128)
                        >> 8) as u8
                })
                .collect();
            assert_eq!(actual, expected, "luma_rgb_slice pixels={pixels}");

            let mut expanded = vec![0u8; pixels * 3];
            expand_gray_to_rgb(&mut expanded, &actual);
            let expected_rgb: Vec<u8> = actual.iter().flat_map(|&g| [g, g, g]).collect();
            assert_eq!(expanded, expected_rgb, "expand_gray_to_rgb pixels={pixels}");
        }
    }

    #[test]
    fn decode_ppm_and_decode_ppm_gray_match_across_max_values_and_errors() {
        let limits = DecodeLimits {
            max_pixels: 100_000,
            max_dimension: 1_000,
            max_compressed_bytes: 1_000_000,
        };
        for max_value in [15u32, 255] {
            let mut ppm = format!("P6\n11 7\n{max_value}\n").into_bytes();
            for i in 0..(11 * 7 * 3) {
                ppm.push(((i * 19 + 5) % (max_value as usize + 1)) as u8);
            }
            let full = decode_ppm(Cursor::new(&ppm), limits).unwrap();
            let gray = decode_ppm_gray(Cursor::new(&ppm), limits).unwrap();
            assert_eq!(gray, full.gray);

            // Truncated payload is rejected by both decoders.
            let truncated = &ppm[..ppm.len() - 1];
            assert!(decode_ppm(Cursor::new(truncated), limits).is_err());
            assert!(decode_ppm_gray(Cursor::new(truncated), limits).is_err());

            // Trailing byte is rejected by both decoders.
            let mut trailing = ppm.clone();
            trailing.push(0);
            assert!(decode_ppm(Cursor::new(&trailing), limits).is_err());
            assert!(decode_ppm_gray(Cursor::new(&trailing), limits).is_err());
        }
    }

    #[test]
    fn adam7_one_by_one_expected_data_len_counts_only_nonempty_passes() {
        let header = PngHeader {
            width: 1,
            height: 1,
            color_type: PngColorType::Rgb8,
            bit_depth: 8,
            interlace_method: 1,
            ihdr: [0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 1],
        };
        // Only pass 1 has samples (1 filter byte + 3 RGB bytes); empty passes emit no filter byte.
        assert_eq!(header.expected_data_len().unwrap(), 4);
    }

    #[test]
    fn compressed_data_limit_leaves_room_for_every_row_and_stays_bounded() {
        let limit = |width, height, interlace_method| {
            PngHeader {
                width,
                height,
                color_type: PngColorType::Gray8,
                bit_depth: 8,
                interlace_method,
                ihdr: [0; 13],
            }
            .max_compressed_len()
            .unwrap()
        };
        const FIXED: usize = 64 * 1024;
        assert_eq!(limit(1, 40_000, 0), 40_000 * (2 * 2 + 10) + FIXED);
        // Adam7 has 75,000 rows here, each with a filter byte and framing of its own.
        assert!(limit(8, 40_000, 1) >= 2 * (320_000 + 75_000) + 75_000 * 10);
        // Rows alone never admit more than 64 MiB over twice the pixels.
        assert_eq!(
            limit(1, 100_000_000, 0),
            2 * 200_000_000 + 64 * 1024 * 1024 + FIXED
        );
    }

    #[test]
    fn p4_encode_decode_round_trips_and_reports_exact_non_binary_coordinates() {
        let mut image = GrayImage::new(19, 5, 255);
        for y in 0..5 {
            for x in 0..19 {
                if (x * 3 + y * 5) % 4 == 0 {
                    image.set(x, y, 0);
                }
            }
        }
        let encoded = encode_p4(&image).unwrap();
        let decoded = decode_p4(&encoded, 1024, 1024).unwrap();
        assert_eq!(decoded, image);

        // Non-binary pixel inside an 8-pixel chunk reports exact (x, y).
        let mut bad_chunk = image.clone();
        bad_chunk.set(11, 2, 128);
        let err = encode_p4(&bad_chunk).unwrap_err().to_string();
        assert!(err.contains("128 at (11, 2)"), "unexpected error: {err}");

        // Non-binary pixel in the tail remainder reports exact (x, y).
        let mut bad_tail = image;
        bad_tail.set(18, 4, 1);
        let err = encode_p4(&bad_tail).unwrap_err().to_string();
        assert!(err.contains("1 at (18, 4)"), "unexpected error: {err}");
    }

    #[test]
    fn staged_png_and_tiff_deflate_round_trip_beyond_64k_staging_buffer() {
        let width = 128usize;
        let height = 200usize;
        let mut rgb = vec![0u8; width * height * 3];
        for (i, byte) in rgb.iter_mut().enumerate() {
            *byte = ((i * 37 + i / 17) & 0xFF) as u8;
        }
        let png = encode_png(PixelBuffer::Rgb {
            width,
            height,
            stride: width * 3,
            data: &rgb,
        })
        .unwrap();
        let decoded = decode_png(
            png.as_slice(),
            DecodeLimits {
                max_pixels: (width * height) as u64,
                max_dimension: 1024,
                max_compressed_bytes: png.len(),
            },
        )
        .unwrap();
        assert_eq!(decoded.rgb.data(), rgb.as_slice());

        let mut rgba = vec![0u8; width * height * 4];
        for (i, byte) in rgba.iter_mut().enumerate() {
            *byte = ((i * 29 + i / 13) & 0xFF) as u8;
        }
        let strip = encode_tiff_rgba_strip_deflate(width, height, &rgba).unwrap();
        let mut inflated = Vec::new();
        ZlibDecoder::new(strip.as_slice())
            .read_to_end(&mut inflated)
            .unwrap();
        let row_bytes = width * 4;
        assert_eq!(inflated.len(), row_bytes * height);
        for row in inflated.chunks_exact_mut(row_bytes) {
            for idx in 4..row_bytes {
                row[idx] = row[idx].wrapping_add(row[idx - 4]);
            }
        }
        assert_eq!(inflated, rgba);
    }

    #[test]
    fn composite_channel_and_rgba_simd_helpers_are_bit_exact() {
        for v in 0u8..=255 {
            for a in 0u8..=255 {
                let ref_val = ((u32::from(v) * u32::from(a) + 255u32 * u32::from(255u8 - a) + 127)
                    / 255) as u8;
                assert_eq!(composite_channel(v, a), ref_val, "v={v} a={a}");
            }
        }
        for pixels in [0usize, 1, 7, 15, 16, 17, 31, 32, 33, 65] {
            let rgba: Vec<u8> = (0..pixels * 4)
                .map(|i| ((i * 53 + 17) & 0xFF) as u8)
                .collect();
            let mut actual_comp = vec![0u8; pixels * 3];
            composite_rgba_to_rgb_row(&mut actual_comp, &rgba);
            let expected_comp: Vec<u8> = rgba
                .chunks_exact(4)
                .flat_map(|p| {
                    [
                        composite_channel(p[0], p[3]),
                        composite_channel(p[1], p[3]),
                        composite_channel(p[2], p[3]),
                    ]
                })
                .collect();
            assert_eq!(actual_comp, expected_comp, "composite pixels={pixels}");

            let mut actual_gray = vec![0u8; pixels];
            let mut actual_rgb = vec![0u8; pixels * 3];
            luma_and_strip_rgba_slice(&mut actual_gray, Some(&mut actual_rgb), &rgba);
            let expected_gray: Vec<u8> = rgba.chunks_exact(4).map(luma).collect();
            let expected_rgb: Vec<u8> = rgba
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            assert_eq!(actual_gray, expected_gray, "rgba gray pixels={pixels}");
            assert_eq!(actual_rgb, expected_rgb, "rgba rgb pixels={pixels}");

            let mut gray_only = vec![0u8; pixels];
            luma_and_strip_rgba_slice(&mut gray_only, None, &rgba);
            assert_eq!(gray_only, expected_gray, "rgba gray-only pixels={pixels}");
        }
    }

    #[test]
    fn encode_p4_simd_matches_reference_across_widths_and_errors() {
        for width in [1usize, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 49, 65] {
            let mut image = GrayImage::new(width, 3, 255);
            for y in 0..3 {
                for x in 0..width {
                    if (x * 5 + y * 7 + (x ^ y)) % 3 == 0 {
                        image.set(x, y, 0);
                    }
                }
            }
            let encoded = encode_p4(&image).unwrap();
            let decoded = decode_p4(&encoded, 10_000, 1024).unwrap();
            assert_eq!(decoded, image, "width={width}");
        }
        // Non-binary pixel inside a 16-pixel SIMD block reports exact (x, y).
        let mut bad = GrayImage::new(40, 2, 255);
        bad.set(23, 1, 77);
        let err = encode_p4(&bad).unwrap_err().to_string();
        assert!(err.contains("77 at (23, 1)"), "unexpected error: {err}");
    }

    #[test]
    fn multi_idat_chunk_png_decodes_and_passes_through_identically() {
        let (width, height) = (173usize, 139usize);
        let rgb: Vec<u8> = (0..width * height * 3)
            .map(|i| ((i * 41 + (i >> 3) * 17) & 0xFF) as u8)
            .collect();
        let single_idat = encode_png_fast(PixelBuffer::Rgb {
            width,
            height,
            stride: width * 3,
            data: &rgb,
        })
        .unwrap();
        let pt = read_png_passthrough(
            single_idat.as_slice(),
            PassthroughLimits {
                max_pixels: 100_000,
                max_dimension: 1024,
                max_icc_profile_bytes: 1024,
            },
        )
        .unwrap();
        // Rebuild the PNG with 512-byte IDAT chunks to exercise geometric growth.
        let mut multi_idat = PNG_SIGNATURE.to_vec();
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&(width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, PngColorType::Rgb8 as u8, 0, 0, 0]);
        append_png_chunk(&mut multi_idat, b"IHDR", &ihdr).unwrap();
        for chunk in pt.idat.chunks(512) {
            append_png_chunk(&mut multi_idat, b"IDAT", chunk).unwrap();
        }
        append_png_chunk(&mut multi_idat, b"IEND", &[]).unwrap();

        let pt_multi = read_png_passthrough(
            multi_idat.as_slice(),
            PassthroughLimits {
                max_pixels: 100_000,
                max_dimension: 1024,
                max_icc_profile_bytes: 1024,
            },
        )
        .unwrap();
        assert_eq!(pt_multi.idat, pt.idat);

        let decoded = decode_png(
            multi_idat.as_slice(),
            DecodeLimits {
                max_pixels: 100_000,
                max_dimension: 1024,
                max_compressed_bytes: multi_idat.len(),
            },
        )
        .unwrap();
        assert_eq!(decoded.rgb.data(), rgb.as_slice());
    }
}
