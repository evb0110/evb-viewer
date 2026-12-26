use std::{borrow::Cow, io::Cursor};

use jpeg_encoder::{ColorType, Encoder as JpegEncoder, QuantizationTableType, SamplingFactor};
use zune_jpeg::{
    zune_core::{colorspace::ColorSpace, options::DecoderOptions},
    JpegDecoder,
};

use crate::{assert_pixel_limit, is_rgb_data_grayscale, read_u16_be, Result, CM_PER_INCH};

const JPEG_APP0_MARKER: u8 = 0xE0;
const JPEG_APP2_MARKER: u8 = 0xE2;
const JPEG_START_OF_SCAN_MARKER: u8 = 0xDA;

#[derive(Debug)]
pub struct JpegMetadata {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    /// Horizontal and vertical density, each from its own JFIF axis.
    pub dpi: Option<(u32, u32)>,
    pub icc_profile: Option<Vec<u8>>,
    pub orientation: u16,
}

/// Upper pixel bound for two-pass Huffman optimization so full-frame block
/// buffering stays bounded (up to ~48 MiB grayscale / ~144 MiB RGB). Above this
/// threshold `jpeg-encoder` streams MCU strips without buffering the whole frame.
pub const OPTIMIZED_HUFFMAN_MAX_PIXELS: usize = 16_000_000;

/// Peak encoder-internal heap allocated by `encode_pixels_as_jpeg` for an image
/// of `width x height` with `channels` (`1` or `3`), matching `jpeg-encoder`'s
/// full-frame `row + AlignedBlock` buffers under `OPTIMIZED_HUFFMAN_MAX_PIXELS`
/// and streaming MCU-strip row buffers above it.
pub fn estimate_jpeg_encode_working_set_bytes(width: u32, height: u32, channels: u8) -> u64 {
    let total_pixels = u64::from(width).saturating_mul(u64::from(height));
    let comps: u64 = if channels == 1 { 1 } else { 3 };
    let mcu: u64 = if channels == 1 { 8 } else { 16 };
    let buffer_width = u64::from(width).div_ceil(mcu).saturating_mul(mcu);
    if total_pixels <= OPTIMIZED_HUFFMAN_MAX_PIXELS as u64 {
        let buffer_height = u64::from(height).div_ceil(mcu).saturating_mul(mcu);
        let padded_pixels = buffer_width.saturating_mul(buffer_height);
        // Full-frame `row` (`u8`) + quantized `blocks` (`AlignedBlock = [i16; 64]`, 2 B/px) per component.
        padded_pixels.saturating_mul(comps).saturating_mul(3)
    } else {
        buffer_width.saturating_mul(mcu).saturating_mul(comps)
    }
}

/// Upper bound on an assembled JPEG ICC profile (at most 255 APP2 chunks,
/// 65,519 payload bytes each = 16,707,345 < 16 MiB). Preflight sums raw
/// chunks before sequence/count validation, so malformed streams can exceed
/// it and will fail assembly without allocating the assembled copy.
#[cfg(not(target_family = "wasm"))]
const MAX_JPEG_ICC_PROFILE_BYTES: usize = 16 * 1024 * 1024;

/// Frame facts and the total APP2 ICC chunk payload length, read without
/// copying any ICC bytes, so admission can reserve profile assembly before
/// the full metadata parse runs.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct JpegPreflight {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    pub icc_chunk_bytes: u64,
}

#[cfg(not(target_family = "wasm"))]
impl JpegPreflight {
    /// Heap `parse_jpeg_metadata` allocates for the ICC profile: one copy of
    /// every chunk, plus the assembled profile when it is within the limit.
    pub fn icc_profile_working_bytes(&self) -> u64 {
        let assembled = if self.icc_chunk_bytes <= MAX_JPEG_ICC_PROFILE_BYTES as u64 {
            self.icc_chunk_bytes
        } else {
            0
        };
        self.icc_chunk_bytes.saturating_add(assembled)
    }
}

#[cfg(not(target_family = "wasm"))]
pub fn preflight_jpeg_metadata(bytes: &[u8]) -> Result<JpegPreflight> {
    let mut icc_chunk_bytes = 0u64;
    let frame = walk_jpeg_metadata(bytes, |_, _, chunk| {
        icc_chunk_bytes = icc_chunk_bytes.saturating_add(chunk.len() as u64);
    })?;
    Ok(JpegPreflight {
        width: frame.width,
        height: frame.height,
        components: frame.components,
        icc_chunk_bytes,
    })
}

pub fn parse_jpeg_metadata(bytes: &[u8]) -> Result<JpegMetadata> {
    let mut icc_chunks: Vec<(u8, u8, Vec<u8>)> = Vec::new();
    let frame = walk_jpeg_metadata(bytes, |sequence, total, chunk| {
        icc_chunks.push((sequence, total, chunk.to_vec()));
    })?;
    let icc_profile = assemble_icc_profile(icc_chunks)?;
    Ok(JpegMetadata {
        width: frame.width,
        height: frame.height,
        components: frame.components,
        dpi: frame.dpi,
        orientation: frame.orientation,
        icc_profile,
    })
}

struct JpegFrame {
    orientation: u16,
    width: u32,
    height: u32,
    components: u8,
    dpi: Option<(u32, u32)>,
}

/// Validates the JPEG marker structure and hands each well-formed APP2 ICC
/// chunk (`sequence`, `total`, payload) to `on_icc_chunk` without copying it.
fn walk_jpeg_metadata(
    bytes: &[u8],
    mut on_icc_chunk: impl FnMut(u8, u8, &[u8]),
) -> Result<JpegFrame> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Invalid JPEG payload".into());
    }

    let mut offset = 2usize;
    let mut dpi = None;
    let mut exif_dpi = None;
    let mut orientation = 1;
    let mut dimensions = None;
    let mut frame_component_ids = None;
    let mut saw_scan = false;
    let mut pending_marker = None;

    loop {
        let marker = match pending_marker.take() {
            Some(marker) => marker,
            None => read_jpeg_marker(bytes, &mut offset)?,
        };

        if marker == 0xD9 {
            if !saw_scan {
                return Err("JPEG ended before its first scan".into());
            }
            break;
        }
        if marker == 0xD8 {
            return Err("Unexpected JPEG SOI marker".into());
        }
        if marker == 0x01 {
            continue;
        }
        if (0xD0..=0xD7).contains(&marker) {
            return Err("JPEG restart marker appeared outside scan data".into());
        }

        let segment_length = read_u16_be(bytes, offset).ok_or("Truncated JPEG segment")? as usize;
        let segment_end = offset
            .checked_add(segment_length)
            .ok_or("Invalid JPEG segment length")?;
        if segment_length < 2 || segment_end > bytes.len() {
            return Err("Invalid JPEG segment length".into());
        }

        if marker == JPEG_START_OF_SCAN_MARKER {
            validate_start_of_scan(
                bytes,
                offset,
                segment_length,
                dimensions,
                frame_component_ids.as_deref(),
            )?;
            offset = segment_end;
            saw_scan = true;
            pending_marker = Some(read_marker_after_scan(bytes, &mut offset)?);
            continue;
        }

        if marker == JPEG_APP0_MARKER {
            dpi = dpi.or_else(|| read_jfif_dpi(bytes, offset, segment_length));
        }
        if marker == 0xe1 && !saw_scan {
            if let Some(metadata) = exif_metadata(&bytes[offset + 2..segment_end]) {
                orientation = metadata.orientation;
                exif_dpi = exif_dpi.or(metadata.dpi);
            }
        }
        if marker == JPEG_APP2_MARKER && segment_length >= 16 {
            let payload = &bytes[offset + 2..segment_end];
            if payload.starts_with(b"ICC_PROFILE\0") {
                let sequence = payload[12];
                let total = payload[13];
                if sequence > 0 && total > 0 && sequence <= total {
                    on_icc_chunk(sequence, total, &payload[14..]);
                }
            }
        }

        if is_jpeg_sof_marker(marker) {
            if dimensions.is_some() {
                return Err("JPEG contains multiple frame headers".into());
            }
            if segment_length < 8 {
                return Err("Invalid JPEG SOF segment".into());
            }
            let precision = *bytes.get(offset + 2).ok_or("Missing JPEG precision")?;
            if precision != 8 {
                return Err(format!(
                    "Unsupported JPEG SOF precision: {precision} (only 8-bit supported)"
                )
                .into());
            }
            let height = read_u16_be(bytes, offset + 3).ok_or("Missing JPEG height")? as u32;
            let width = read_u16_be(bytes, offset + 5).ok_or("Missing JPEG width")? as u32;
            let components = *bytes
                .get(offset + 7)
                .ok_or("Missing JPEG component count")?;
            let expected_length = 8usize
                .checked_add(
                    (components as usize)
                        .checked_mul(3)
                        .ok_or("Invalid JPEG component count")?,
                )
                .ok_or("Invalid JPEG SOF segment")?;
            if components == 0 || segment_length != expected_length {
                return Err("Invalid JPEG SOF component table".into());
            }
            let mut component_ids = Vec::new();
            component_ids
                .try_reserve_exact(components as usize)
                .map_err(|_| "Unable to reserve JPEG component table")?;
            for component_index in 0..components as usize {
                let component_id = bytes[offset + 8 + component_index * 3];
                if component_ids.contains(&component_id) {
                    return Err("JPEG frame contains duplicate component identifiers".into());
                }
                component_ids.push(component_id);
            }
            dimensions = Some((width, height, components));
            frame_component_ids = Some(component_ids);
        }

        offset = segment_end;
    }

    let (width, height, components) = dimensions.ok_or("Missing JPEG dimensions")?;
    if !matches!(components, 1 | 3) {
        return Err(format!("Unsupported JPEG component count: {components}").into());
    }
    Ok(JpegFrame {
        orientation,
        width,
        height,
        components,
        dpi: dpi.or(exif_dpi),
    })
}

struct ExifMetadata {
    orientation: u16,
    dpi: Option<(u32, u32)>,
}

/// Reads EXIF orientation from an IFD0 payload (with or without the JPEG prefix).
pub fn exif_orientation(payload: &[u8]) -> u16 {
    exif_metadata(payload).map_or(1, |metadata| metadata.orientation)
}

// APP1 may hold XMP instead. Read only IFD0 and never follow Exif subdirectory offsets.
fn exif_metadata(payload: &[u8]) -> Option<ExifMetadata> {
    let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
    type EndianReaders = (fn([u8; 2]) -> u16, fn([u8; 4]) -> u32);
    let (read_u16, read_u32): EndianReaders = match tiff.get(..4)? {
        b"II*\0" => (u16::from_le_bytes, u32::from_le_bytes),
        b"MM\0*" => (u16::from_be_bytes, u32::from_be_bytes),
        _ => return None,
    };
    let ifd = read_u32(tiff.get(4..8)?.try_into().ok()?) as usize;
    if ifd < 8 {
        return None;
    }
    let entries_start = ifd.checked_add(2)?;
    let count = read_u16(tiff.get(ifd..entries_start)?.try_into().ok()?);
    let entries_end = entries_start.checked_add(usize::from(count).checked_mul(12)?)?;
    let ifd_end = entries_end.checked_add(4)?;
    // A directory cut short still counts for the entries it holds.
    let entries = tiff.get(entries_start..entries_end.min(tiff.len()))?;
    let mut orientation = None;
    let mut x_resolution = None;
    let mut y_resolution = None;
    let mut unit = None;
    let rational = |entry: &[u8]| -> Option<f64> {
        if read_u16(entry.get(2..4)?.try_into().ok()?) != 5
            || read_u32(entry.get(4..8)?.try_into().ok()?) != 1
        {
            return None;
        }
        let offset = read_u32(entry.get(8..12)?.try_into().ok()?) as usize;
        let end = offset.checked_add(8)?;
        if offset < 8 || (offset < ifd_end && end > ifd) {
            return None;
        }
        let value = tiff.get(offset..end)?;
        let numerator = read_u32(value.get(..4)?.try_into().ok()?);
        let denominator = read_u32(value.get(4..8)?.try_into().ok()?);
        (numerator > 0 && denominator > 0).then(|| f64::from(numerator) / f64::from(denominator))
    };
    for entry in entries.chunks_exact(12) {
        match read_u16([entry[0], entry[1]]) {
            0x112
                if orientation.is_none()
                    && read_u16([entry[2], entry[3]]) == 3
                    && read_u32([entry[4], entry[5], entry[6], entry[7]]) == 1 =>
            {
                let value = read_u16([entry[8], entry[9]]);
                orientation = (1..=8).contains(&value).then_some(value);
            }
            0x11a => x_resolution = x_resolution.or_else(|| rational(entry)),
            0x11b => y_resolution = y_resolution.or_else(|| rational(entry)),
            0x128
                if read_u16([entry[2], entry[3]]) == 3
                    && read_u32([entry[4], entry[5], entry[6], entry[7]]) == 1 =>
            {
                unit = unit.or(Some(read_u16([entry[8], entry[9]])));
            }
            _ => {}
        }
    }
    let dpi = (|| {
        let factor = match unit? {
            2 => 1.0,
            3 => CM_PER_INCH,
            _ => return None,
        };
        let per_inch = |resolution: f64| {
            let dpi = (resolution * factor).round();
            (dpi >= 1.0 && dpi <= f64::from(u32::MAX)).then_some(dpi as u32)
        };
        Some((per_inch(x_resolution?)?, per_inch(y_resolution?)?))
    })();
    Some(ExifMetadata {
        orientation: orientation.unwrap_or(1),
        dpi,
    })
}

pub fn validate_jpeg_decodable(bytes: &[u8], width: u32, height: u32) -> Result<()> {
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(width as usize)
        .set_max_height(height as usize)
        .jpeg_set_out_colorspace(ColorSpace::Luma);
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(bytes), options);
    decoder
        .decode()
        .map(|_| ())
        .map_err(|error| format!("JPEG scan data is not decodable: {error}").into())
}

/// A JPEG decoded and encoded again by [`recompress_jpeg`].
pub struct RecompressedJpeg {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The encoder stored one gray channel: the source was gray, or color
    /// with every pixel neutral.
    pub grayscale: bool,
}

/// Encodes 8-bit gray (`channels == 1`) or RGB (`channels == 3`) pixels as a
/// JPEG stream and returns `(bytes, pdf_color_space)`. Neutral RGB images are
/// stored as 1-channel `DeviceGray`.
pub fn encode_pixels_as_jpeg(
    pixels: &[u8],
    width: u32,
    height: u32,
    channels: u8,
    quality: u8,
) -> Result<(Vec<u8>, &'static str)> {
    if width == 0 || height == 0 {
        return Err("JPEG dimensions must be non-zero".into());
    }
    if !matches!(channels, 1 | 3) {
        return Err(format!("Unsupported JPEG channel count: {channels}").into());
    }
    let width_u16 =
        u16::try_from(width).map_err(|_| format!("JPEG width is too large to encode: {width}"))?;
    let height_u16 = u16::try_from(height)
        .map_err(|_| format!("JPEG height is too large to encode: {height}"))?;
    let total_pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or("JPEG pixel count overflow")?;
    let expected_len = total_pixels
        .checked_mul(usize::from(channels))
        .ok_or("JPEG pixel payload size overflow")?;
    if pixels.len() != expected_len {
        return Err(format!(
            "JPEG pixel payload length {} does not match {}x{}x{}",
            pixels.len(),
            width,
            height,
            channels
        )
        .into());
    }
    let (encoded_pixels, color_type, color_space): (Cow<'_, [u8]>, ColorType, &'static str) =
        if channels == 1 {
            (Cow::Borrowed(pixels), ColorType::Luma, "DeviceGray")
        } else if is_rgb_data_grayscale(pixels, total_pixels) {
            (
                Cow::Owned(extract_rgb_channel0(pixels, total_pixels)),
                ColorType::Luma,
                "DeviceGray",
            )
        } else {
            (Cow::Borrowed(pixels), ColorType::Rgb, "DeviceRGB")
        };

    let mut data = Vec::new();
    let mut encoder = JpegEncoder::new(&mut data, quality);
    encoder.set_quantization_tables(
        QuantizationTableType::ImageMagick,
        QuantizationTableType::ImageMagick,
    );
    if total_pixels <= OPTIMIZED_HUFFMAN_MAX_PIXELS {
        encoder.set_optimized_huffman_tables(true);
    }
    if matches!(color_type, ColorType::Rgb) {
        encoder.set_sampling_factor(SamplingFactor::R_4_2_0);
    }
    encoder.encode(&encoded_pixels, width_u16, height_u16, color_type)?;
    Ok((data, color_space))
}

/// Resizes interleaved 8-bit gray or RGB pixels using area averaging when
/// downscaling. Rejects upscaling or malformed source buffers.
pub fn resize_pixels(
    pixels: &[u8],
    source_width: u32,
    source_height: u32,
    channels: u8,
    next_width: u32,
    next_height: u32,
    max_pixels: u64,
) -> Result<Vec<u8>> {
    if source_width == 0 || source_height == 0 {
        return Err("Source dimensions must be non-zero".into());
    }
    if !matches!(channels, 1 | 3) {
        return Err(format!("Unsupported channel count for resize: {channels}").into());
    }
    let sw = source_width as usize;
    let sh = source_height as usize;
    let ch = usize::from(channels);
    let expected_source_len = sw
        .checked_mul(sh)
        .and_then(|value| value.checked_mul(ch))
        .ok_or("Source pixel payload size overflow")?;
    if pixels.len() != expected_source_len {
        return Err(format!(
            "Source pixel payload length {} does not match {}x{}x{}",
            pixels.len(),
            source_width,
            source_height,
            channels
        )
        .into());
    }
    assert_pixel_limit(next_width, next_height, max_pixels)?;
    if next_width > source_width || next_height > source_height {
        return Err("Resized image dimensions cannot exceed source dimensions".into());
    }
    if source_width == next_width && source_height == next_height {
        return Ok(pixels.to_vec());
    }
    let nw = next_width as usize;
    let nh = next_height as usize;
    let output_len = nw
        .checked_mul(nh)
        .and_then(|value| value.checked_mul(ch))
        .ok_or("Resized pixel payload size overflow")?;

    if sw.is_multiple_of(nw) && sh.is_multiple_of(nh) {
        return Ok(resize_exact_integer_box(
            pixels,
            sw,
            nw,
            nh,
            ch,
            sw / nw,
            sh / nh,
            output_len,
        ));
    }

    #[derive(Clone, Copy)]
    struct XSpan {
        sx_start: usize,
        sx_end: usize,
        first_ox: f64,
        last_ox: f64,
    }

    #[derive(Clone, Copy)]
    struct Tap3 {
        sx: usize,
        w0: f64,
        w1: f64,
        w2: f64,
    }

    #[derive(Clone, Copy)]
    struct Tap34 {
        sx: usize,
        last_sx: usize,
        mid2_mask: u8,
        first_ox: f64,
        last_ox: f64,
    }

    enum HKernel {
        Tap3 { taps: Vec<Tap3>, safe_nw: usize },
        Tap34 { taps: Vec<Tap34>, safe_nw: usize },
        General,
    }

    let mut output = vec![0u8; output_len];
    let scale_x = sw as f64 / nw as f64;
    let scale_y = sh as f64 / nh as f64;
    let source_row_len = sw * ch;
    let dst_row_len = nw * ch;

    let mut x_spans = Vec::with_capacity(nw);
    let mut span_xs = Vec::with_capacity(nw);
    let mut min_span = usize::MAX;
    let mut max_span = 0usize;
    for x in 0..nw {
        let x0 = x as f64 * scale_x;
        let x1 = (x + 1) as f64 * scale_x;
        let sx_start = x0.floor() as usize;
        let sx_end = x1.ceil().min(sw as f64) as usize;
        let len = sx_end.saturating_sub(sx_start);
        min_span = min_span.min(len);
        max_span = max_span.max(len);
        let first_ox = if sx_start < sx_end {
            ((sx_start + 1) as f64).min(x1) - (sx_start as f64).max(x0)
        } else {
            0.0
        };
        let last_ox = if sx_end > sx_start + 1 {
            let last = sx_end - 1;
            ((last + 1) as f64).min(x1) - (last as f64).max(x0)
        } else {
            0.0
        };
        x_spans.push(XSpan {
            sx_start,
            sx_end,
            first_ox,
            last_ox,
        });
        span_xs.push(x1 - x0);
    }

    let h_kernel = if min_span >= 1 && max_span <= 3 {
        let mut taps = Vec::with_capacity(nw);
        let mut safe_nw = nw;
        for (i, span) in x_spans.iter().enumerate() {
            let len = span.sx_end - span.sx_start;
            let (w0, w1, w2) = match len {
                1 => (span.first_ox, 0.0, 0.0),
                2 => (span.first_ox, span.last_ox, 0.0),
                _ => (span.first_ox, 1.0, span.last_ox),
            };
            if safe_nw == nw && span.sx_start + 2 >= sw {
                safe_nw = i;
            }
            taps.push(Tap3 {
                sx: span.sx_start,
                w0,
                w1,
                w2,
            });
        }
        HKernel::Tap3 { taps, safe_nw }
    } else if min_span >= 3 && max_span <= 4 {
        let mut taps = Vec::with_capacity(nw);
        let mut safe_nw = nw;
        for (i, span) in x_spans.iter().enumerate() {
            let len = span.sx_end - span.sx_start;
            if safe_nw == nw && span.sx_start + 3 >= sw {
                safe_nw = i;
            }
            taps.push(Tap34 {
                sx: span.sx_start,
                last_sx: span.sx_end - 1,
                mid2_mask: if len == 4 { 0xFF } else { 0x00 },
                first_ox: span.first_ox,
                last_ox: span.last_ox,
            });
        }
        HKernel::Tap34 { taps, safe_nw }
    } else {
        HKernel::General
    };

    let fill_h_row_general = |src_row: &[u8], h_row: &mut [f64], spans: &[XSpan]| {
        if ch == 1 {
            for (dst, span) in h_row.iter_mut().zip(spans) {
                if span.sx_start >= span.sx_end {
                    *dst = 0.0;
                    continue;
                }
                let mut sum = if span.first_ox > 0.0 {
                    f64::from(src_row[span.sx_start]) * span.first_ox
                } else {
                    0.0
                };
                let interior_end = span.sx_end.saturating_sub(1);
                if span.sx_start + 1 < interior_end {
                    let mut interior_sum = 0u32;
                    for &px in &src_row[span.sx_start + 1..interior_end] {
                        interior_sum = interior_sum.wrapping_add(u32::from(px));
                    }
                    sum += f64::from(interior_sum);
                }
                if span.sx_end > span.sx_start + 1 && span.last_ox > 0.0 {
                    sum += f64::from(src_row[span.sx_end - 1]) * span.last_ox;
                }
                *dst = sum;
            }
        } else {
            for (dst, span) in h_row.chunks_exact_mut(3).zip(spans) {
                if span.sx_start >= span.sx_end {
                    dst.fill(0.0);
                    continue;
                }
                let (mut s0, mut s1, mut s2) = if span.first_ox > 0.0 {
                    let base = span.sx_start * 3;
                    (
                        f64::from(src_row[base]) * span.first_ox,
                        f64::from(src_row[base + 1]) * span.first_ox,
                        f64::from(src_row[base + 2]) * span.first_ox,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                let interior_end = span.sx_end.saturating_sub(1);
                if span.sx_start + 1 < interior_end {
                    let interior = &src_row[(span.sx_start + 1) * 3..interior_end * 3];
                    let (mut i0, mut i1, mut i2) = (0u32, 0u32, 0u32);
                    for px in interior.chunks_exact(3) {
                        i0 = i0.wrapping_add(u32::from(px[0]));
                        i1 = i1.wrapping_add(u32::from(px[1]));
                        i2 = i2.wrapping_add(u32::from(px[2]));
                    }
                    s0 += f64::from(i0);
                    s1 += f64::from(i1);
                    s2 += f64::from(i2);
                }
                if span.sx_end > span.sx_start + 1 && span.last_ox > 0.0 {
                    let base = (span.sx_end - 1) * 3;
                    s0 += f64::from(src_row[base]) * span.last_ox;
                    s1 += f64::from(src_row[base + 1]) * span.last_ox;
                    s2 += f64::from(src_row[base + 2]) * span.last_ox;
                }
                dst[0] = s0;
                dst[1] = s1;
                dst[2] = s2;
            }
        }
    };

    // Separable 2-pass streaming row-band resize: every source row is read once
    // sequentially into `h_row` (caching boundary rows shared between adjacent
    // output rows), then accumulated vertically into `v_row` in L2-resident memory.
    let mut h_row = vec![0.0f64; dst_row_len];
    let mut v_row = vec![0.0f64; dst_row_len];
    let mut cached_sy: Option<usize> = None;

    for y in 0..nh {
        let y0 = y as f64 * scale_y;
        let y1 = (y + 1) as f64 * scale_y;
        let sy_start = y0.floor() as usize;
        let mut sy_end = y1.ceil().min(sh as f64) as usize;
        while sy_end > sy_start {
            let sy = sy_end - 1;
            let oy = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
            if oy > 0.0 {
                break;
            }
            sy_end -= 1;
        }
        let span_y = y1 - y0;
        let out_row = &mut output[y * dst_row_len..(y + 1) * dst_row_len];
        if sy_start >= sy_end {
            out_row.fill(0);
            continue;
        }

        let mut initialized = false;
        for sy in sy_start..sy_end {
            let overlap_y = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
            if overlap_y <= 0.0 {
                continue;
            }
            if cached_sy != Some(sy) {
                let src_row = &pixels[sy * source_row_len..(sy + 1) * source_row_len];
                match &h_kernel {
                    HKernel::Tap3 { taps, safe_nw } => {
                        let safe_nw = *safe_nw;
                        if ch == 1 {
                            for (dst, tap) in h_row[..safe_nw].iter_mut().zip(&taps[..safe_nw]) {
                                let sx = tap.sx;
                                let p0 = f64::from(src_row[sx]) * tap.w0;
                                let p1 = f64::from(src_row[sx + 1]) * tap.w1;
                                let p2 = f64::from(src_row[sx + 2]) * tap.w2;
                                *dst = (p0 + p1) + p2;
                            }
                            if safe_nw < nw {
                                fill_h_row_general(
                                    src_row,
                                    &mut h_row[safe_nw..],
                                    &x_spans[safe_nw..],
                                );
                            }
                        } else {
                            for (dst, tap) in h_row[..safe_nw * 3]
                                .chunks_exact_mut(3)
                                .zip(&taps[..safe_nw])
                            {
                                let b = tap.sx * 3;
                                dst[0] = (f64::from(src_row[b]) * tap.w0
                                    + f64::from(src_row[b + 3]) * tap.w1)
                                    + f64::from(src_row[b + 6]) * tap.w2;
                                dst[1] = (f64::from(src_row[b + 1]) * tap.w0
                                    + f64::from(src_row[b + 4]) * tap.w1)
                                    + f64::from(src_row[b + 7]) * tap.w2;
                                dst[2] = (f64::from(src_row[b + 2]) * tap.w0
                                    + f64::from(src_row[b + 5]) * tap.w1)
                                    + f64::from(src_row[b + 8]) * tap.w2;
                            }
                            if safe_nw < nw {
                                fill_h_row_general(
                                    src_row,
                                    &mut h_row[safe_nw * 3..],
                                    &x_spans[safe_nw..],
                                );
                            }
                        }
                    }
                    HKernel::Tap34 { taps, safe_nw } => {
                        let safe_nw = *safe_nw;
                        if ch == 1 {
                            for (dst, tap) in h_row[..safe_nw].iter_mut().zip(&taps[..safe_nw]) {
                                let sx = tap.sx;
                                let mid = u32::from(src_row[sx + 1])
                                    .wrapping_add(u32::from(src_row[sx + 2] & tap.mid2_mask));
                                *dst = (f64::from(src_row[sx]) * tap.first_ox + f64::from(mid))
                                    + f64::from(src_row[tap.last_sx]) * tap.last_ox;
                            }
                            if safe_nw < nw {
                                fill_h_row_general(
                                    src_row,
                                    &mut h_row[safe_nw..],
                                    &x_spans[safe_nw..],
                                );
                            }
                        } else {
                            for (dst, tap) in h_row[..safe_nw * 3]
                                .chunks_exact_mut(3)
                                .zip(&taps[..safe_nw])
                            {
                                let b = tap.sx * 3;
                                let lb = tap.last_sx * 3;
                                let m = tap.mid2_mask;
                                let m0 = u32::from(src_row[b + 3])
                                    .wrapping_add(u32::from(src_row[b + 6] & m));
                                let m1 = u32::from(src_row[b + 4])
                                    .wrapping_add(u32::from(src_row[b + 7] & m));
                                let m2 = u32::from(src_row[b + 5])
                                    .wrapping_add(u32::from(src_row[b + 8] & m));
                                dst[0] = (f64::from(src_row[b]) * tap.first_ox + f64::from(m0))
                                    + f64::from(src_row[lb]) * tap.last_ox;
                                dst[1] = (f64::from(src_row[b + 1]) * tap.first_ox + f64::from(m1))
                                    + f64::from(src_row[lb + 1]) * tap.last_ox;
                                dst[2] = (f64::from(src_row[b + 2]) * tap.first_ox + f64::from(m2))
                                    + f64::from(src_row[lb + 2]) * tap.last_ox;
                            }
                            if safe_nw < nw {
                                fill_h_row_general(
                                    src_row,
                                    &mut h_row[safe_nw * 3..],
                                    &x_spans[safe_nw..],
                                );
                            }
                        }
                    }
                    HKernel::General => fill_h_row_general(src_row, &mut h_row, &x_spans),
                }
                cached_sy = Some(sy);
            }

            let is_last = sy + 1 == sy_end;
            if is_last {
                if !initialized {
                    if ch == 1 {
                        if overlap_y == 1.0 {
                            write_scaled_gray_single(out_row, &h_row, &span_xs, span_y);
                        } else {
                            write_scaled_gray_single_weighted(
                                out_row, &h_row, &span_xs, overlap_y, span_y,
                            );
                        }
                    } else if overlap_y == 1.0 {
                        write_scaled_rgb_single(out_row, &h_row, &span_xs, span_y);
                    } else {
                        write_scaled_rgb_single_weighted(
                            out_row, &h_row, &span_xs, overlap_y, span_y,
                        );
                    }
                } else if ch == 1 {
                    if overlap_y == 1.0 {
                        write_scaled_gray_accum(out_row, &v_row, &h_row, &span_xs, span_y);
                    } else {
                        write_scaled_gray_accum_weighted(
                            out_row, &v_row, &h_row, &span_xs, overlap_y, span_y,
                        );
                    }
                } else if overlap_y == 1.0 {
                    write_scaled_rgb_accum(out_row, &v_row, &h_row, &span_xs, span_y);
                } else {
                    write_scaled_rgb_accum_weighted(
                        out_row, &v_row, &h_row, &span_xs, overlap_y, span_y,
                    );
                }
            } else if !initialized {
                if overlap_y == 1.0 {
                    v_row.copy_from_slice(&h_row);
                } else {
                    for (v, &h) in v_row.iter_mut().zip(&h_row) {
                        *v = h * overlap_y;
                    }
                }
                initialized = true;
            } else if overlap_y == 1.0 {
                for (v, &h) in v_row.iter_mut().zip(&h_row) {
                    *v += h;
                }
            } else {
                for (v, &h) in v_row.iter_mut().zip(&h_row) {
                    *v += h * overlap_y;
                }
            }
        }
    }
    Ok(output)
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_div_round_clamp_u8x2(
    num: std::arch::aarch64::float64x2_t,
    den: std::arch::aarch64::float64x2_t,
    zero: std::arch::aarch64::float64x2_t,
    c255: std::arch::aarch64::float64x2_t,
) -> (u8, u8) {
    use std::arch::aarch64::{
        vcvtq_u64_f64, vdivq_f64, vgetq_lane_u64, vmaxq_f64, vminq_f64, vrndaq_f64,
    };
    let q = vdivq_f64(num, den);
    let r = vminq_f64(vmaxq_f64(vrndaq_f64(q), zero), c255);
    let u = vcvtq_u64_f64(r);
    (vgetq_lane_u64::<0>(u) as u8, vgetq_lane_u64::<1>(u) as u8)
}

#[inline]
fn write_scaled_gray_single(out: &mut [u8], h_row: &[f64], span_xs: &[f64], span_y: f64) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vdupq_n_f64, vld1q_f64, vmulq_f64};
        let mut i = 0usize;
        let len = out.len();
        // SAFETY: NEON is baseline on aarch64; `i + 2 <= len`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let sy = vdupq_n_f64(span_y);
            while i + 2 <= len {
                let h = vld1q_f64(h_row.as_ptr().add(i));
                let sx = vld1q_f64(span_xs.as_ptr().add(i));
                let (b0, b1) = neon_div_round_clamp_u8x2(h, vmulq_f64(sx, sy), zero, c255);
                out[i] = b0;
                out[i + 1] = b1;
                i += 2;
            }
        }
        if i < len {
            out[i] = (h_row[i] / (span_xs[i] * span_y)).round().clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for ((target, &h), &sx) in out.iter_mut().zip(h_row).zip(span_xs) {
        *target = (h / (sx * span_y)).round().clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_gray_single_weighted(
    out: &mut [u8],
    h_row: &[f64],
    span_xs: &[f64],
    overlap_y: f64,
    span_y: f64,
) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vdupq_n_f64, vld1q_f64, vmulq_f64};
        let mut i = 0usize;
        let len = out.len();
        // SAFETY: NEON is baseline on aarch64; `i + 2 <= len`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let oy = vdupq_n_f64(overlap_y);
            let sy = vdupq_n_f64(span_y);
            while i + 2 <= len {
                let h = vmulq_f64(vld1q_f64(h_row.as_ptr().add(i)), oy);
                let sx = vld1q_f64(span_xs.as_ptr().add(i));
                let (b0, b1) = neon_div_round_clamp_u8x2(h, vmulq_f64(sx, sy), zero, c255);
                out[i] = b0;
                out[i + 1] = b1;
                i += 2;
            }
        }
        if i < len {
            out[i] = ((h_row[i] * overlap_y) / (span_xs[i] * span_y))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for ((target, &h), &sx) in out.iter_mut().zip(h_row).zip(span_xs) {
        *target = ((h * overlap_y) / (sx * span_y)).round().clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_gray_accum(
    out: &mut [u8],
    v_row: &[f64],
    h_row: &[f64],
    span_xs: &[f64],
    span_y: f64,
) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vaddq_f64, vdupq_n_f64, vld1q_f64, vmulq_f64};
        let mut i = 0usize;
        let len = out.len();
        // SAFETY: NEON is baseline on aarch64; `i + 2 <= len`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let sy = vdupq_n_f64(span_y);
            while i + 2 <= len {
                let sum = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(i)),
                    vld1q_f64(h_row.as_ptr().add(i)),
                );
                let sx = vld1q_f64(span_xs.as_ptr().add(i));
                let (b0, b1) = neon_div_round_clamp_u8x2(sum, vmulq_f64(sx, sy), zero, c255);
                out[i] = b0;
                out[i + 1] = b1;
                i += 2;
            }
        }
        if i < len {
            out[i] = ((v_row[i] + h_row[i]) / (span_xs[i] * span_y))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for (((target, &v), &h), &sx) in out.iter_mut().zip(v_row).zip(h_row).zip(span_xs) {
        *target = ((v + h) / (sx * span_y)).round().clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_gray_accum_weighted(
    out: &mut [u8],
    v_row: &[f64],
    h_row: &[f64],
    span_xs: &[f64],
    overlap_y: f64,
    span_y: f64,
) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vaddq_f64, vdupq_n_f64, vld1q_f64, vmulq_f64};
        let mut i = 0usize;
        let len = out.len();
        // SAFETY: NEON is baseline on aarch64; `i + 2 <= len`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let oy = vdupq_n_f64(overlap_y);
            let sy = vdupq_n_f64(span_y);
            while i + 2 <= len {
                // Separate vmulq + vaddq (not FMA) to keep IEEE 754 bit-exactness.
                let sum = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(i)),
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(i)), oy),
                );
                let sx = vld1q_f64(span_xs.as_ptr().add(i));
                let (b0, b1) = neon_div_round_clamp_u8x2(sum, vmulq_f64(sx, sy), zero, c255);
                out[i] = b0;
                out[i + 1] = b1;
                i += 2;
            }
        }
        if i < len {
            out[i] = ((v_row[i] + h_row[i] * overlap_y) / (span_xs[i] * span_y))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for (((target, &v), &h), &sx) in out.iter_mut().zip(v_row).zip(h_row).zip(span_xs) {
        *target = ((v + h * overlap_y) / (sx * span_y))
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_rgb_single(out: &mut [u8], h_row: &[f64], span_xs: &[f64], span_y: f64) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vdupq_n_f64, vld1q_f64, vmulq_f64, vtrn1q_f64, vtrn2q_f64};
        let nw = span_xs.len();
        let mut x = 0usize;
        // SAFETY: NEON is baseline on aarch64; `x + 2 <= nw`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let sy = vdupq_n_f64(span_y);
            while x + 2 <= nw {
                let b = x * 3;
                let area = vmulq_f64(vld1q_f64(span_xs.as_ptr().add(x)), sy);
                let a00 = vtrn1q_f64(area, area);
                let a11 = vtrn2q_f64(area, area);
                let (o0, o1) =
                    neon_div_round_clamp_u8x2(vld1q_f64(h_row.as_ptr().add(b)), a00, zero, c255);
                let (o2, o3) = neon_div_round_clamp_u8x2(
                    vld1q_f64(h_row.as_ptr().add(b + 2)),
                    area,
                    zero,
                    c255,
                );
                let (o4, o5) = neon_div_round_clamp_u8x2(
                    vld1q_f64(h_row.as_ptr().add(b + 4)),
                    a11,
                    zero,
                    c255,
                );
                out[b] = o0;
                out[b + 1] = o1;
                out[b + 2] = o2;
                out[b + 3] = o3;
                out[b + 4] = o4;
                out[b + 5] = o5;
                x += 2;
            }
        }
        if x < nw {
            let b = x * 3;
            let area = span_xs[x] * span_y;
            out[b] = (h_row[b] / area).round().clamp(0.0, 255.0) as u8;
            out[b + 1] = (h_row[b + 1] / area).round().clamp(0.0, 255.0) as u8;
            out[b + 2] = (h_row[b + 2] / area).round().clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for ((target, hs), &sx) in out
        .chunks_exact_mut(3)
        .zip(h_row.chunks_exact(3))
        .zip(span_xs)
    {
        let area = sx * span_y;
        target[0] = (hs[0] / area).round().clamp(0.0, 255.0) as u8;
        target[1] = (hs[1] / area).round().clamp(0.0, 255.0) as u8;
        target[2] = (hs[2] / area).round().clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_rgb_single_weighted(
    out: &mut [u8],
    h_row: &[f64],
    span_xs: &[f64],
    overlap_y: f64,
    span_y: f64,
) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vdupq_n_f64, vld1q_f64, vmulq_f64, vtrn1q_f64, vtrn2q_f64};
        let nw = span_xs.len();
        let mut x = 0usize;
        // SAFETY: NEON is baseline on aarch64; `x + 2 <= nw`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let oy = vdupq_n_f64(overlap_y);
            let sy = vdupq_n_f64(span_y);
            while x + 2 <= nw {
                let b = x * 3;
                let area = vmulq_f64(vld1q_f64(span_xs.as_ptr().add(x)), sy);
                let a00 = vtrn1q_f64(area, area);
                let a11 = vtrn2q_f64(area, area);
                let (o0, o1) = neon_div_round_clamp_u8x2(
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(b)), oy),
                    a00,
                    zero,
                    c255,
                );
                let (o2, o3) = neon_div_round_clamp_u8x2(
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(b + 2)), oy),
                    area,
                    zero,
                    c255,
                );
                let (o4, o5) = neon_div_round_clamp_u8x2(
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(b + 4)), oy),
                    a11,
                    zero,
                    c255,
                );
                out[b] = o0;
                out[b + 1] = o1;
                out[b + 2] = o2;
                out[b + 3] = o3;
                out[b + 4] = o4;
                out[b + 5] = o5;
                x += 2;
            }
        }
        if x < nw {
            let b = x * 3;
            let area = span_xs[x] * span_y;
            out[b] = ((h_row[b] * overlap_y) / area).round().clamp(0.0, 255.0) as u8;
            out[b + 1] = ((h_row[b + 1] * overlap_y) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[b + 2] = ((h_row[b + 2] * overlap_y) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for ((target, hs), &sx) in out
        .chunks_exact_mut(3)
        .zip(h_row.chunks_exact(3))
        .zip(span_xs)
    {
        let area = sx * span_y;
        target[0] = ((hs[0] * overlap_y) / area).round().clamp(0.0, 255.0) as u8;
        target[1] = ((hs[1] * overlap_y) / area).round().clamp(0.0, 255.0) as u8;
        target[2] = ((hs[2] * overlap_y) / area).round().clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_rgb_accum(
    out: &mut [u8],
    v_row: &[f64],
    h_row: &[f64],
    span_xs: &[f64],
    span_y: f64,
) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vaddq_f64, vdupq_n_f64, vld1q_f64, vmulq_f64, vtrn1q_f64, vtrn2q_f64,
        };
        let nw = span_xs.len();
        let mut x = 0usize;
        // SAFETY: NEON is baseline on aarch64; `x + 2 <= nw`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let sy = vdupq_n_f64(span_y);
            while x + 2 <= nw {
                let b = x * 3;
                let area = vmulq_f64(vld1q_f64(span_xs.as_ptr().add(x)), sy);
                let a00 = vtrn1q_f64(area, area);
                let a11 = vtrn2q_f64(area, area);
                let s0 = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(b)),
                    vld1q_f64(h_row.as_ptr().add(b)),
                );
                let s1 = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(b + 2)),
                    vld1q_f64(h_row.as_ptr().add(b + 2)),
                );
                let s2 = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(b + 4)),
                    vld1q_f64(h_row.as_ptr().add(b + 4)),
                );
                let (o0, o1) = neon_div_round_clamp_u8x2(s0, a00, zero, c255);
                let (o2, o3) = neon_div_round_clamp_u8x2(s1, area, zero, c255);
                let (o4, o5) = neon_div_round_clamp_u8x2(s2, a11, zero, c255);
                out[b] = o0;
                out[b + 1] = o1;
                out[b + 2] = o2;
                out[b + 3] = o3;
                out[b + 4] = o4;
                out[b + 5] = o5;
                x += 2;
            }
        }
        if x < nw {
            let b = x * 3;
            let area = span_xs[x] * span_y;
            out[b] = ((v_row[b] + h_row[b]) / area).round().clamp(0.0, 255.0) as u8;
            out[b + 1] = ((v_row[b + 1] + h_row[b + 1]) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[b + 2] = ((v_row[b + 2] + h_row[b + 2]) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for (((target, vs), hs), &sx) in out
        .chunks_exact_mut(3)
        .zip(v_row.chunks_exact(3))
        .zip(h_row.chunks_exact(3))
        .zip(span_xs)
    {
        let area = sx * span_y;
        target[0] = ((vs[0] + hs[0]) / area).round().clamp(0.0, 255.0) as u8;
        target[1] = ((vs[1] + hs[1]) / area).round().clamp(0.0, 255.0) as u8;
        target[2] = ((vs[2] + hs[2]) / area).round().clamp(0.0, 255.0) as u8;
    }
}

#[inline]
fn write_scaled_rgb_accum_weighted(
    out: &mut [u8],
    v_row: &[f64],
    h_row: &[f64],
    span_xs: &[f64],
    overlap_y: f64,
    span_y: f64,
) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vaddq_f64, vdupq_n_f64, vld1q_f64, vmulq_f64, vtrn1q_f64, vtrn2q_f64,
        };
        let nw = span_xs.len();
        let mut x = 0usize;
        // SAFETY: NEON is baseline on aarch64; `x + 2 <= nw`.
        unsafe {
            let zero = vdupq_n_f64(0.0);
            let c255 = vdupq_n_f64(255.0);
            let oy = vdupq_n_f64(overlap_y);
            let sy = vdupq_n_f64(span_y);
            while x + 2 <= nw {
                let b = x * 3;
                let area = vmulq_f64(vld1q_f64(span_xs.as_ptr().add(x)), sy);
                let a00 = vtrn1q_f64(area, area);
                let a11 = vtrn2q_f64(area, area);
                let s0 = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(b)),
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(b)), oy),
                );
                let s1 = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(b + 2)),
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(b + 2)), oy),
                );
                let s2 = vaddq_f64(
                    vld1q_f64(v_row.as_ptr().add(b + 4)),
                    vmulq_f64(vld1q_f64(h_row.as_ptr().add(b + 4)), oy),
                );
                let (o0, o1) = neon_div_round_clamp_u8x2(s0, a00, zero, c255);
                let (o2, o3) = neon_div_round_clamp_u8x2(s1, area, zero, c255);
                let (o4, o5) = neon_div_round_clamp_u8x2(s2, a11, zero, c255);
                out[b] = o0;
                out[b + 1] = o1;
                out[b + 2] = o2;
                out[b + 3] = o3;
                out[b + 4] = o4;
                out[b + 5] = o5;
                x += 2;
            }
        }
        if x < nw {
            let b = x * 3;
            let area = span_xs[x] * span_y;
            out[b] = ((v_row[b] + h_row[b] * overlap_y) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[b + 1] = ((v_row[b + 1] + h_row[b + 1] * overlap_y) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[b + 2] = ((v_row[b + 2] + h_row[b + 2] * overlap_y) / area)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    for (((target, vs), hs), &sx) in out
        .chunks_exact_mut(3)
        .zip(v_row.chunks_exact(3))
        .zip(h_row.chunks_exact(3))
        .zip(span_xs)
    {
        let area = sx * span_y;
        target[0] = ((vs[0] + hs[0] * overlap_y) / area)
            .round()
            .clamp(0.0, 255.0) as u8;
        target[1] = ((vs[1] + hs[1] * overlap_y) / area)
            .round()
            .clamp(0.0, 255.0) as u8;
        target[2] = ((vs[2] + hs[2] * overlap_y) / area)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

fn extract_rgb_channel0(pixels: &[u8], total_pixels: usize) -> Vec<u8> {
    let mut grayscale = vec![0u8; total_pixels];
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vld3q_u8, vst1q_u8};
        let mut src_chunks = pixels[..total_pixels * 3].chunks_exact(48);
        let mut dst_chunks = grayscale.chunks_exact_mut(16);
        for (src, dst) in src_chunks.by_ref().zip(dst_chunks.by_ref()) {
            // SAFETY: `src` is 48 bytes and `dst` is 16 bytes; NEON is baseline on aarch64.
            unsafe {
                let rgb = vld3q_u8(src.as_ptr());
                vst1q_u8(dst.as_mut_ptr(), rgb.0);
            }
        }
        for (src, dst) in src_chunks
            .remainder()
            .chunks_exact(3)
            .zip(dst_chunks.into_remainder().iter_mut())
        {
            *dst = src[0];
        }
        grayscale
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for (src, dst) in pixels[..total_pixels * 3]
            .chunks_exact(3)
            .zip(grayscale.iter_mut())
        {
            *dst = src[0];
        }
        grayscale
    }
}

#[allow(clippy::too_many_arguments)]
fn resize_exact_integer_box(
    pixels: &[u8],
    sw: usize,
    nw: usize,
    nh: usize,
    ch: usize,
    kx: usize,
    ky: usize,
    output_len: usize,
) -> Vec<u8> {
    let mut output = vec![0u8; output_len];
    let src_row_len = sw * ch;
    let dst_row_len = nw * ch;

    if kx == 2 && ky == 2 {
        if ch == 1 {
            for y in 0..nh {
                let r0 = &pixels[(y * 2) * src_row_len..(y * 2 + 1) * src_row_len];
                let r1 = &pixels[(y * 2 + 1) * src_row_len..(y * 2 + 2) * src_row_len];
                let dst = &mut output[y * dst_row_len..(y + 1) * dst_row_len];
                #[cfg(target_arch = "aarch64")]
                {
                    use std::arch::aarch64::{
                        vaddq_u16, vcombine_u8, vld1q_u8, vpaddlq_u8, vrshrn_n_u16, vst1q_u8,
                    };
                    let mut x = 0usize;
                    while x + 16 <= nw {
                        let sx = x * 2;
                        // SAFETY: `sx + 32 <= sw` and `x + 16 <= nw`; NEON is baseline on aarch64.
                        unsafe {
                            let a0 = vpaddlq_u8(vld1q_u8(r0.as_ptr().add(sx)));
                            let a1 = vpaddlq_u8(vld1q_u8(r0.as_ptr().add(sx + 16)));
                            let b0 = vpaddlq_u8(vld1q_u8(r1.as_ptr().add(sx)));
                            let b1 = vpaddlq_u8(vld1q_u8(r1.as_ptr().add(sx + 16)));
                            let lo = vrshrn_n_u16::<2>(vaddq_u16(a0, b0));
                            let hi = vrshrn_n_u16::<2>(vaddq_u16(a1, b1));
                            vst1q_u8(dst.as_mut_ptr().add(x), vcombine_u8(lo, hi));
                        }
                        x += 16;
                    }
                    for (dx, target) in dst[x..].iter_mut().enumerate() {
                        let sx = (x + dx) * 2;
                        let sum = u32::from(r0[sx])
                            .wrapping_add(u32::from(r0[sx + 1]))
                            .wrapping_add(u32::from(r1[sx]))
                            .wrapping_add(u32::from(r1[sx + 1]));
                        *target = ((sum + 2) >> 2) as u8;
                    }
                }
                #[cfg(not(target_arch = "aarch64"))]
                {
                    for (x, target) in dst.iter_mut().enumerate() {
                        let sx = x * 2;
                        let sum = u32::from(r0[sx])
                            .wrapping_add(u32::from(r0[sx + 1]))
                            .wrapping_add(u32::from(r1[sx]))
                            .wrapping_add(u32::from(r1[sx + 1]));
                        *target = ((sum + 2) >> 2) as u8;
                    }
                }
            }
            return output;
        }
        for y in 0..nh {
            let r0 = &pixels[(y * 2) * src_row_len..(y * 2 + 1) * src_row_len];
            let r1 = &pixels[(y * 2 + 1) * src_row_len..(y * 2 + 2) * src_row_len];
            let dst = &mut output[y * dst_row_len..(y + 1) * dst_row_len];
            for ((p0, p1), target) in r0
                .chunks_exact(6)
                .zip(r1.chunks_exact(6))
                .zip(dst.chunks_exact_mut(3))
            {
                let s0 = u32::from(p0[0])
                    .wrapping_add(u32::from(p0[3]))
                    .wrapping_add(u32::from(p1[0]))
                    .wrapping_add(u32::from(p1[3]));
                let s1 = u32::from(p0[1])
                    .wrapping_add(u32::from(p0[4]))
                    .wrapping_add(u32::from(p1[1]))
                    .wrapping_add(u32::from(p1[4]));
                let s2 = u32::from(p0[2])
                    .wrapping_add(u32::from(p0[5]))
                    .wrapping_add(u32::from(p1[2]))
                    .wrapping_add(u32::from(p1[5]));
                target[0] = ((s0 + 2) >> 2) as u8;
                target[1] = ((s1 + 2) >> 2) as u8;
                target[2] = ((s2 + 2) >> 2) as u8;
            }
        }
        return output;
    }

    let area = (kx * ky) as u32;
    let half = area / 2;
    let mut accum = vec![0u32; dst_row_len];
    for y in 0..nh {
        accum.fill(0);
        for dy in 0..ky {
            let src_row = &pixels[(y * ky + dy) * src_row_len..(y * ky + dy + 1) * src_row_len];
            if ch == 1 {
                for (acc, group) in accum.iter_mut().zip(src_row.chunks_exact(kx)) {
                    let mut s = 0u32;
                    for &v in group {
                        s = s.wrapping_add(u32::from(v));
                    }
                    *acc = acc.wrapping_add(s);
                }
            } else {
                for (acc, group) in accum.chunks_exact_mut(3).zip(src_row.chunks_exact(kx * 3)) {
                    let (mut s0, mut s1, mut s2) = (0u32, 0u32, 0u32);
                    for px in group.chunks_exact(3) {
                        s0 = s0.wrapping_add(u32::from(px[0]));
                        s1 = s1.wrapping_add(u32::from(px[1]));
                        s2 = s2.wrapping_add(u32::from(px[2]));
                    }
                    acc[0] = acc[0].wrapping_add(s0);
                    acc[1] = acc[1].wrapping_add(s1);
                    acc[2] = acc[2].wrapping_add(s2);
                }
            }
        }
        let out_row = &mut output[y * dst_row_len..(y + 1) * dst_row_len];
        for (target, &sum) in out_row.iter_mut().zip(&accum) {
            *target = ((sum + half) / area) as u8;
        }
    }
    output
}

/// Decodes an 8-bit gray or RGB JPEG, shrinks it to `width` x `height` by
/// area averaging, and encodes it again at `quality`. The new size may not
/// exceed the source's; the same size keeps every pixel.
pub fn recompress_jpeg(
    bytes: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    max_pixels: u64,
) -> Result<RecompressedJpeg> {
    recompress_jpeg_with_options(bytes, width, height, quality, max_pixels, false)
}

/// Converts interleaved RGB8 pixels to one 8-bit luma channel with the
/// ITU-R BT.601 weights JPEG's own YCbCr transform uses.
pub fn rgb_to_luma(pixels: &[u8]) -> Vec<u8> {
    let count = pixels.len() / 3;
    let mut out = vec![0u8; count];

    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vaddq_u32, vcombine_u16, vcombine_u8, vdup_n_u16, vdupq_n_s32, vdupq_n_u32,
            vget_high_u16, vget_high_u8, vget_low_u16, vget_low_u8, vld3q_u8, vmlal_u16, vmovl_u8,
            vmovn_u16, vmovn_u32, vmull_u16, vqdmulhq_s32, vreinterpretq_s32_u32,
            vreinterpretq_u32_s32, vst1q_u8,
        };
        let mut src_chunks = pixels[..count * 3].chunks_exact(48);
        let mut dst_chunks = out.chunks_exact_mut(16);
        // SAFETY: NEON is baseline on aarch64; chunks are 48 and 16 bytes.
        unsafe {
            let kr = vdup_n_u16(299);
            let kg = vdup_n_u16(587);
            let kb = vdup_n_u16(114);
            let bias = vdupq_n_u32(500);
            // ceil(2^31 / 1000) = 2_147_484; exact floor(x / 1000) for all x <= 255_500.
            let inv = vdupq_n_s32(2_147_484);
            for (src, dst) in src_chunks.by_ref().zip(dst_chunks.by_ref()) {
                let rgb = vld3q_u8(src.as_ptr());
                let r_lo = vmovl_u8(vget_low_u8(rgb.0));
                let g_lo = vmovl_u8(vget_low_u8(rgb.1));
                let b_lo = vmovl_u8(vget_low_u8(rgb.2));
                let r_hi = vmovl_u8(vget_high_u8(rgb.0));
                let g_hi = vmovl_u8(vget_high_u8(rgb.1));
                let b_hi = vmovl_u8(vget_high_u8(rgb.2));

                let mut s0 = vmull_u16(vget_low_u16(r_lo), kr);
                s0 = vmlal_u16(s0, vget_low_u16(g_lo), kg);
                s0 = vmlal_u16(s0, vget_low_u16(b_lo), kb);
                s0 = vaddq_u32(s0, bias);
                let q0 = vreinterpretq_u32_s32(vqdmulhq_s32(vreinterpretq_s32_u32(s0), inv));

                let mut s1 = vmull_u16(vget_high_u16(r_lo), kr);
                s1 = vmlal_u16(s1, vget_high_u16(g_lo), kg);
                s1 = vmlal_u16(s1, vget_high_u16(b_lo), kb);
                s1 = vaddq_u32(s1, bias);
                let q1 = vreinterpretq_u32_s32(vqdmulhq_s32(vreinterpretq_s32_u32(s1), inv));

                let mut s2 = vmull_u16(vget_low_u16(r_hi), kr);
                s2 = vmlal_u16(s2, vget_low_u16(g_hi), kg);
                s2 = vmlal_u16(s2, vget_low_u16(b_hi), kb);
                s2 = vaddq_u32(s2, bias);
                let q2 = vreinterpretq_u32_s32(vqdmulhq_s32(vreinterpretq_s32_u32(s2), inv));

                let mut s3 = vmull_u16(vget_high_u16(r_hi), kr);
                s3 = vmlal_u16(s3, vget_high_u16(g_hi), kg);
                s3 = vmlal_u16(s3, vget_high_u16(b_hi), kb);
                s3 = vaddq_u32(s3, bias);
                let q3 = vreinterpretq_u32_s32(vqdmulhq_s32(vreinterpretq_s32_u32(s3), inv));

                let lo16 = vcombine_u16(vmovn_u32(q0), vmovn_u32(q1));
                let hi16 = vcombine_u16(vmovn_u32(q2), vmovn_u32(q3));
                vst1q_u8(
                    dst.as_mut_ptr(),
                    vcombine_u8(vmovn_u16(lo16), vmovn_u16(hi16)),
                );
            }
        }
        for (pixel, target) in src_chunks
            .remainder()
            .chunks_exact(3)
            .zip(dst_chunks.into_remainder().iter_mut())
        {
            let luma = 299u32
                .wrapping_mul(u32::from(pixel[0]))
                .wrapping_add(587u32.wrapping_mul(u32::from(pixel[1])))
                .wrapping_add(114u32.wrapping_mul(u32::from(pixel[2])))
                .wrapping_add(500);
            *target = ((u64::from(luma).wrapping_mul(4_294_968)) >> 32) as u8;
        }
        out
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        for (pixel, target) in pixels[..count * 3].chunks_exact(3).zip(out.iter_mut()) {
            let luma = 299u32
                .wrapping_mul(u32::from(pixel[0]))
                .wrapping_add(587u32.wrapping_mul(u32::from(pixel[1])))
                .wrapping_add(114u32.wrapping_mul(u32::from(pixel[2])))
                .wrapping_add(500);
            // ceil(2^32 / 1000) = 4_294_968; exact for all luma <= 255_500.
            *target = ((u64::from(luma).wrapping_mul(4_294_968)) >> 32) as u8;
        }
        out
    }
}

/// Decodes a JPEG for recompression into its pixels and channel count. A
/// color JPEG bound for gray stores its luma: a YCbCr frame decodes the Y
/// channel alone, skipping the chroma transform and upsampling, and any other
/// color frame decodes as RGB for [`rgb_to_luma`].
fn decode_for_recompress(
    bytes: &[u8],
    metadata: &JpegMetadata,
    grayscale: bool,
) -> Result<(Vec<u8>, u8)> {
    let options = |color_space| {
        DecoderOptions::default()
            .set_strict_mode(true)
            .set_max_width(metadata.width as usize)
            .set_max_height(metadata.height as usize)
            .jpeg_set_out_colorspace(color_space)
    };
    let not_decodable = |error| format!("JPEG scan data is not decodable: {error}");
    let (pixels, channels) = match metadata.components {
        1 => {
            let pixels =
                JpegDecoder::new_with_options(Cursor::new(bytes), options(ColorSpace::Luma))
                    .decode()
                    .map_err(not_decodable)?;
            (pixels, 1u8)
        }
        3 if grayscale => {
            let mut decoder =
                JpegDecoder::new_with_options(Cursor::new(bytes), options(ColorSpace::RGB));
            decoder.decode_headers().map_err(not_decodable)?;
            let channels = if decoder.input_colorspace() == Some(ColorSpace::YCbCr) {
                decoder.set_options(options(ColorSpace::Luma));
                1u8
            } else {
                3u8
            };
            let pixels = decoder.decode().map_err(not_decodable)?;
            (pixels, channels)
        }
        3 => {
            let pixels =
                JpegDecoder::new_with_options(Cursor::new(bytes), options(ColorSpace::RGB))
                    .decode()
                    .map_err(not_decodable)?;
            (pixels, 3u8)
        }
        components => {
            return Err(format!("Unsupported JPEG component count: {components}").into());
        }
    };
    if pixels.len() != metadata.width as usize * metadata.height as usize * usize::from(channels) {
        return Err("Decoded JPEG does not match its frame size".into());
    }
    Ok((pixels, channels))
}

/// [`recompress_jpeg`] that, with `grayscale`, stores a color source as one
/// luma channel instead of keeping its color.
pub fn recompress_jpeg_with_options(
    bytes: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    max_pixels: u64,
    grayscale: bool,
) -> Result<RecompressedJpeg> {
    let metadata = parse_jpeg_metadata(bytes)?;
    if width == 0 || height == 0 || width > metadata.width || height > metadata.height {
        return Err("A recompressed JPEG cannot be larger than its source".into());
    }
    assert_pixel_limit(metadata.width, metadata.height, max_pixels)?;
    let (pixels, channels) = decode_for_recompress(bytes, &metadata, grayscale)?;
    let resized = if width == metadata.width && height == metadata.height {
        pixels
    } else {
        resize_pixels(
            &pixels,
            metadata.width,
            metadata.height,
            channels,
            width,
            height,
            max_pixels,
        )?
    };
    let (resized, channels) = if grayscale && channels == 3 {
        (rgb_to_luma(&resized), 1)
    } else {
        (resized, channels)
    };
    let (data, color_space) = encode_pixels_as_jpeg(&resized, width, height, channels, quality)?;
    Ok(RecompressedJpeg {
        data,
        width,
        height,
        grayscale: color_space == "DeviceGray",
    })
}

fn assemble_icc_profile(mut chunks: Vec<(u8, u8, Vec<u8>)>) -> Result<Option<Vec<u8>>> {
    if chunks.is_empty() {
        return Ok(None);
    }
    let expected = chunks[0].1;
    if chunks.len() != expected as usize || chunks.iter().any(|chunk| chunk.1 != expected) {
        return Err("Incomplete JPEG ICC profile".into());
    }
    chunks.sort_by_key(|chunk| chunk.0);
    if chunks
        .iter()
        .enumerate()
        .any(|(index, chunk)| chunk.0 as usize != index + 1)
    {
        return Err("Invalid JPEG ICC profile sequence".into());
    }
    let total_len = chunks
        .iter()
        .try_fold(0usize, |total, chunk| total.checked_add(chunk.2.len()))
        .ok_or("JPEG ICC profile is too large")?;
    let mut profile = Vec::with_capacity(total_len);
    for (_, _, chunk) in chunks {
        profile.extend_from_slice(&chunk);
    }
    Ok(Some(profile))
}

pub(crate) fn read_jpeg_marker(bytes: &[u8], offset: &mut usize) -> Result<u8> {
    if bytes.get(*offset) != Some(&0xFF) {
        return Err("Invalid JPEG marker prefix".into());
    }
    while bytes.get(*offset) == Some(&0xFF) {
        *offset += 1;
    }
    let marker = *bytes.get(*offset).ok_or("Truncated JPEG marker")?;
    *offset += 1;
    if marker == 0x00 || marker == 0xFF {
        return Err("Invalid JPEG marker".into());
    }
    Ok(marker)
}

fn validate_start_of_scan(
    bytes: &[u8],
    offset: usize,
    segment_length: usize,
    dimensions: Option<(u32, u32, u8)>,
    frame_component_ids: Option<&[u8]>,
) -> Result<()> {
    let (_, _, frame_components) = dimensions.ok_or("JPEG scan appeared before dimensions")?;
    let scan_components = *bytes.get(offset + 2).ok_or("Invalid JPEG SOS segment")?;
    let expected_length = 6usize
        .checked_add(
            (scan_components as usize)
                .checked_mul(2)
                .ok_or("Invalid JPEG SOS component count")?,
        )
        .ok_or("Invalid JPEG SOS segment")?;
    if scan_components == 0
        || scan_components > frame_components
        || segment_length != expected_length
    {
        return Err("Invalid JPEG SOS component table".into());
    }
    let frame_component_ids = frame_component_ids.ok_or("Missing JPEG frame component table")?;
    let mut scan_component_ids = Vec::new();
    scan_component_ids
        .try_reserve_exact(scan_components as usize)
        .map_err(|_| "Unable to reserve JPEG scan component table")?;
    for component_index in 0..scan_components as usize {
        let component_id = bytes[offset + 3 + component_index * 2];
        if !frame_component_ids.contains(&component_id) {
            return Err("JPEG scan references an unknown frame component".into());
        }
        if scan_component_ids.contains(&component_id) {
            return Err("JPEG scan contains duplicate component identifiers".into());
        }
        scan_component_ids.push(component_id);
    }
    Ok(())
}

#[inline]
fn find_byte_ff(bytes: &[u8], start: usize) -> Option<usize> {
    let slice = bytes.get(start..)?;
    let mut i = 0usize;

    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vceqq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8};
        // SAFETY: NEON is baseline on aarch64; `i + 32 <= slice.len()`.
        unsafe {
            let ff = vdupq_n_u8(0xFF);
            while i + 32 <= slice.len() {
                let v0 = vceqq_u8(vld1q_u8(slice.as_ptr().add(i)), ff);
                let v1 = vceqq_u8(vld1q_u8(slice.as_ptr().add(i + 16)), ff);
                if vmaxvq_u8(vorrq_u8(v0, v1)) != 0 {
                    for j in 0..32 {
                        if slice[i + j] == 0xFF {
                            return Some(start + i + j);
                        }
                    }
                }
                i = i.wrapping_add(32);
            }
        }
    }

    while i + 8 <= slice.len() {
        let word = u64::from_ne_bytes([
            slice[i],
            slice[i + 1],
            slice[i + 2],
            slice[i + 3],
            slice[i + 4],
            slice[i + 5],
            slice[i + 6],
            slice[i + 7],
        ]);
        let inv = !word;
        let has_zero = inv.wrapping_sub(0x0101_0101_0101_0101) & !inv & 0x8080_8080_8080_8080;
        if has_zero != 0 {
            #[cfg(target_endian = "little")]
            let lane = (has_zero.trailing_zeros() >> 3) as usize;
            #[cfg(target_endian = "big")]
            let lane = (has_zero.leading_zeros() >> 3) as usize;
            return Some(start + i + lane);
        }
        i = i.wrapping_add(8);
    }
    for (j, &b) in slice[i..].iter().enumerate() {
        if b == 0xFF {
            return Some(start + i + j);
        }
    }
    None
}

fn read_marker_after_scan(bytes: &[u8], offset: &mut usize) -> Result<u8> {
    loop {
        let Some(ff_pos) = find_byte_ff(bytes, *offset) else {
            *offset = bytes.len();
            return Err("JPEG scan is missing an EOI marker".into());
        };
        *offset = ff_pos + 1;
        while bytes.get(*offset) == Some(&0xFF) {
            *offset += 1;
        }
        let marker = *bytes.get(*offset).ok_or("Truncated JPEG scan marker")?;
        *offset += 1;
        match marker {
            0x00 | 0xD0..=0xD7 => continue,
            _ => return Ok(marker),
        }
    }
}

fn is_jpeg_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
    )
}

fn read_jfif_dpi(bytes: &[u8], offset: usize, segment_length: usize) -> Option<(u32, u32)> {
    if segment_length < 16 {
        return None;
    }
    if bytes.get(offset + 2..offset + 7)? != b"JFIF\0" {
        return None;
    }

    let units = *bytes.get(offset + 9)?;
    let x_density = read_u16_be(bytes, offset + 10)? as u32;
    let y_density = read_u16_be(bytes, offset + 12)? as u32;
    // A zero axis takes the other's density; with neither there is none.
    let (x_density, y_density) = match (x_density, y_density) {
        (0, 0) => return None,
        (0, y) => (y, y),
        (x, 0) => (x, x),
        axes => axes,
    };
    let per_inch = |density: u32| match units {
        1 => Some(density),
        2 => Some((density as f64 * CM_PER_INCH).round() as u32),
        _ => None,
    };
    Some((per_inch(x_density)?, per_inch(y_density)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rotation_counts_in_a_directory_without_an_end() {
        // One entry of the two announced, and no offset of a next directory.
        let exif = b"II*\0\x08\0\0\0\x02\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        assert_eq!(exif_orientation(exif), 6);
        assert_eq!(exif_orientation(&exif[..20]), 1);
    }

    #[test]
    fn parses_eight_bit_jpeg_sof_precision() {
        let metadata = parse_jpeg_metadata(&jpeg_with_sof_precision(8)).unwrap();

        assert_eq!(metadata.width, 2);
        assert_eq!(metadata.height, 1);
        assert_eq!(metadata.components, 1);
    }

    #[test]
    fn rgb_to_luma_matches_exact_division_across_tails_and_boundaries() {
        let mut rgb = Vec::new();
        // Cover all channel boundary combinations plus deterministic pseudo-random triples.
        for &r in &[0u8, 1, 2, 127, 128, 254, 255] {
            for &g in &[0u8, 1, 2, 127, 128, 254, 255] {
                for &b in &[0u8, 1, 2, 127, 128, 254, 255] {
                    rgb.extend_from_slice(&[r, g, b]);
                }
            }
        }
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..4096 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            rgb.push((state >> 56) as u8);
            rgb.push((state >> 48) as u8);
            rgb.push((state >> 40) as u8);
        }
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, rgb.len() / 3] {
            let slice = &rgb[..len * 3];
            let actual = rgb_to_luma(slice);
            let expected: Vec<u8> = slice
                .chunks_exact(3)
                .map(|px| {
                    ((299 * u32::from(px[0])
                        + 587 * u32::from(px[1])
                        + 114 * u32::from(px[2])
                        + 500)
                        / 1000) as u8
                })
                .collect();
            assert_eq!(actual, expected, "len={len}");
        }
    }

    #[test]
    fn keeps_each_jfif_density_axis() {
        let mut bytes = jpeg_with_sof_precision(8);
        // APP0 JFIF 1.1 in dots per inch: 300 across, 150 down.
        let app0 = [
            0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x01, 0x01, 0x2C,
            0x00, 0x96, 0x00, 0x00,
        ];
        bytes.splice(2..2, app0);
        assert_eq!(parse_jpeg_metadata(&bytes).unwrap().dpi, Some((300, 150)));
        // Dots per centimeter convert each axis on its own.
        bytes[13] = 0x02;
        assert_eq!(parse_jpeg_metadata(&bytes).unwrap().dpi, Some((762, 381)));
        // A zero axis takes the other's density.
        bytes[13] = 0x01;
        bytes[16] = 0x00;
        bytes[17] = 0x00;
        assert_eq!(parse_jpeg_metadata(&bytes).unwrap().dpi, Some((300, 300)));
    }

    #[test]
    fn rejects_non_eight_bit_jpeg_sof_precision() {
        let result = parse_jpeg_metadata(&jpeg_with_sof_precision(12));

        assert!(result.is_err());
    }

    #[test]
    fn rejects_jpeg_truncated_after_sof() {
        let mut jpeg = jpeg_with_sof_precision(8);
        jpeg.truncate(jpeg.len() - 2);

        let error = parse_jpeg_metadata(&jpeg).unwrap_err();

        assert!(error.to_string().contains("EOI") || error.to_string().contains("Truncated"));
    }

    #[test]
    fn rejects_jpeg_with_truncated_scan_marker() {
        let mut jpeg = jpeg_with_sof_precision(8);
        jpeg.truncate(jpeg.len() - 2);
        jpeg.push(0xff);

        let error = parse_jpeg_metadata(&jpeg).unwrap_err();

        assert!(error.to_string().contains("Truncated JPEG scan marker"));
    }

    #[test]
    fn accepts_structurally_complete_progressive_jpeg_scans() {
        let jpeg = jpeg_with_scans(0xc2, 8, true);

        let metadata = parse_jpeg_metadata(&jpeg).unwrap();

        assert_eq!((metadata.width, metadata.height), (2, 1));
    }

    #[test]
    fn rejects_scan_that_references_unknown_frame_component() {
        let mut jpeg = jpeg_with_sof_precision(8);
        let scan_component_id = jpeg
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap()
            + 5;
        jpeg[scan_component_id] = 2;

        let error = parse_jpeg_metadata(&jpeg).unwrap_err();

        assert!(error.to_string().contains("unknown frame component"));
    }

    #[test]
    fn parses_progressive_rgb_with_stuffed_bytes_restart_empty_com_and_jfif_thumbnail() {
        let jpeg = progressive_rgb_jpeg();
        let metadata = parse_jpeg_metadata(&jpeg).unwrap();
        assert_eq!(metadata.width, 2);
        assert_eq!(metadata.height, 1);
        assert_eq!(metadata.components, 3);
        assert_eq!(metadata.dpi, Some((300, 150)));
        assert_eq!(metadata.icc_profile, None);
    }

    #[test]
    fn rejects_malformed_soi_markers_and_sof_sos_tables() {
        for short in [&[][..], &[0xFF][..]] {
            let err = parse_jpeg_metadata(short).unwrap_err();
            assert!(err.to_string().contains("Invalid JPEG payload"), "{err}");
        }

        let valid = jpeg_with_sof_precision(8);
        let mut bad_soi_0 = valid.clone();
        bad_soi_0[0] = 0x00;
        assert!(parse_jpeg_metadata(&bad_soi_0)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG payload"));

        let mut bad_soi_1 = valid.clone();
        bad_soi_1[1] = 0x00;
        assert!(parse_jpeg_metadata(&bad_soi_1)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG payload"));

        // Invalid 0x00 marker after SOI must be rejected rather than parsed as a segment.
        let mut bad_marker = valid.clone();
        bad_marker.splice(2..2, [0xFF, 0x00, 0x00, 0x02]);
        assert!(parse_jpeg_metadata(&bad_marker)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG marker"));

        // APP2 declaring a length past EOF must return a segment-length error without panicking.
        let mut oversized_app2 = vec![0xFF, 0xD8, 0xFF, 0xE2, 0x00, 0x40];
        oversized_app2.extend_from_slice(b"ICC_PROFILE\0\x01\x01AB");
        assert!(parse_jpeg_metadata(&oversized_app2)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG segment length"));

        // SOF with one extra byte (length 12 instead of 11 for 1 component).
        let mut extra_sof = valid.clone();
        extra_sof[5] = 0x0C;
        extra_sof.insert(15, 0x00);
        assert!(parse_jpeg_metadata(&extra_sof)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG SOF component table"));

        // Zero-component SOS of length 6.
        let zero_comp_sos = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x02, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xDA, 0x00, 0x06, 0x00, 0x00, 0x3F, 0x00, 0x11, 0xFF, 0xD9,
        ];
        assert!(parse_jpeg_metadata(&zero_comp_sos)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG SOS component table"));

        // One-component SOS of length 9 (one extra byte).
        let mut extra_sos = valid;
        let sos_pos = extra_sos
            .windows(2)
            .position(|window| window == [0xFF, 0xDA])
            .unwrap();
        extra_sos[sos_pos + 3] = 0x09;
        extra_sos.insert(sos_pos + 10, 0x00);
        assert!(parse_jpeg_metadata(&extra_sos)
            .unwrap_err()
            .to_string()
            .contains("Invalid JPEG SOS component table"));
    }

    #[test]
    fn assembles_out_of_order_and_large_multipart_icc_and_rejects_invalid_sequences() {
        fn app2_icc(sequence: u8, total: u8, payload: &[u8]) -> Vec<u8> {
            let segment_len = u16::try_from(16 + payload.len()).unwrap();
            let mut seg = Vec::with_capacity(2 + usize::from(segment_len));
            seg.extend_from_slice(&[0xFF, 0xE2]);
            seg.extend_from_slice(&segment_len.to_be_bytes());
            seg.extend_from_slice(b"ICC_PROFILE\0");
            seg.push(sequence);
            seg.push(total);
            seg.extend_from_slice(payload);
            seg
        }

        let with_segments = |segments: &[Vec<u8>]| {
            let mut jpeg = jpeg_with_sof_precision(8);
            let mut inserted = Vec::new();
            for segment in segments {
                inserted.extend_from_slice(segment);
            }
            jpeg.splice(2..2, inserted);
            jpeg
        };

        // Out-of-order 2/2 then 1/2 assembles to "ABCD".
        let reordered = with_segments(&[app2_icc(2, 2, b"CD"), app2_icc(1, 2, b"AB")]);
        assert_eq!(
            parse_jpeg_metadata(&reordered).unwrap().icc_profile,
            Some(b"ABCD".to_vec())
        );
        #[cfg(not(target_family = "wasm"))]
        {
            let preflight = preflight_jpeg_metadata(&reordered).unwrap();
            assert_eq!(preflight.icc_chunk_bytes, 4);
            assert_eq!(preflight.icc_profile_working_bytes(), 8);

            // Exact 16 MiB boundary and one byte over.
            assert_eq!(
                JpegPreflight {
                    width: 2,
                    height: 1,
                    components: 1,
                    icc_chunk_bytes: 16_777_216,
                }
                .icc_profile_working_bytes(),
                33_554_432
            );
            assert_eq!(
                JpegPreflight {
                    width: 2,
                    height: 1,
                    components: 1,
                    icc_chunk_bytes: 16_777_217,
                }
                .icc_profile_working_bytes(),
                16_777_217
            );
        }

        // 17 maximum-length chunks (17 * 65,519 = 1,113,823 bytes > 1 MiB + 16).
        let chunk_payload = vec![0x5Au8; 65_519];
        let seventeen_chunks: Vec<Vec<u8>> = (1u8..=17)
            .map(|seq| app2_icc(seq, 17, &chunk_payload))
            .collect();
        let large_icc = with_segments(&seventeen_chunks);
        let parsed_large = parse_jpeg_metadata(&large_icc).unwrap();
        let assembled = parsed_large.icc_profile.unwrap();
        assert_eq!(assembled.len(), 17 * 65_519);
        assert_eq!(assembled[0], 0x5A);
        assert_eq!(assembled[assembled.len() - 1], 0x5A);
        #[cfg(not(target_family = "wasm"))]
        {
            let preflight = preflight_jpeg_metadata(&large_icc).unwrap();
            assert_eq!(preflight.icc_chunk_bytes, 1_113_823);
            assert_eq!(preflight.icc_profile_working_bytes(), 2_227_646);
        }

        // Incomplete profiles: 1/2 alone, and 1/2 + 2/3.
        for incomplete in [
            with_segments(&[app2_icc(1, 2, b"AB")]),
            with_segments(&[app2_icc(1, 2, b"AB"), app2_icc(2, 3, b"CD")]),
        ] {
            let err = parse_jpeg_metadata(&incomplete).unwrap_err();
            assert!(
                err.to_string().contains("Incomplete JPEG ICC profile"),
                "{err}"
            );
        }

        // Duplicate sequence 1/2 + 1/2.
        let duplicate = with_segments(&[app2_icc(1, 2, b"AB"), app2_icc(1, 2, b"CD")]);
        let err = parse_jpeg_metadata(&duplicate).unwrap_err();
        assert!(
            err.to_string()
                .contains("Invalid JPEG ICC profile sequence"),
            "{err}"
        );

        // Ignored non-APP2 / short APP2 / out-of-range sequence-total pairs yield None.
        let mut com_with_icc = vec![0xFF, 0xFE, 0x00, 0x12];
        com_with_icc.extend_from_slice(b"ICC_PROFILE\0\x01\x01AB");
        let mut short_app2 = vec![0xFF, 0xE2, 0x00, 0x0E];
        short_app2.extend_from_slice(b"ICC_PROFILE\0");
        for ignored in [
            with_segments(&[com_with_icc]),
            with_segments(&[short_app2]),
            with_segments(&[app2_icc(0, 1, b"AB")]),
            with_segments(&[app2_icc(2, 1, b"AB")]),
        ] {
            assert_eq!(parse_jpeg_metadata(&ignored).unwrap().icc_profile, None);
        }
    }

    fn progressive_rgb_jpeg() -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8];
        // Empty COM segment (length 2).
        jpeg.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x02]);
        // JFIF APP0 length 19: 300x150 DPI plus 1x1 RGB thumbnail (01 02 03).
        jpeg.extend_from_slice(&[
            0xFF, 0xE0, 0x00, 0x13, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x01, 0x01, 0x2C,
            0x00, 0x96, 0x01, 0x01, 0x01, 0x02, 0x03,
        ]);
        // SOF2 2x1 8-bit 3-component frame with IDs 1, 2, 3 (length 17 = 8 + 3*3).
        jpeg.extend_from_slice(&[
            0xFF, 0xC2, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x02, 0x03, 0x01, 0x11, 0x00, 0x02,
            0x11, 0x01, 0x03, 0x11, 0x01,
        ]);
        // Scan 1 (component 1) with stuffed FF 00 and restart marker FF D0.
        jpeg.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x11, 0xFF, 0x00, 0x22,
            0xFF, 0xD0, 0x33,
        ]);
        // Scan 2 (component 2).
        jpeg.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00, 0x44,
        ]);
        // Scan 3 (component 3) and EOI.
        jpeg.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x55, 0xFF, 0xD9,
        ]);
        jpeg
    }

    fn jpeg_with_sof_precision(precision: u8) -> Vec<u8> {
        jpeg_with_scans(0xc0, precision, false)
    }

    fn jpeg_with_scans(sof_marker: u8, precision: u8, progressive: bool) -> Vec<u8> {
        let mut jpeg = vec![
            0xff, 0xd8, 0xff, sof_marker, 0x00, 0x0b, precision, 0x00, 0x01, 0x00, 0x02, 0x01,
            0x01, 0x11, 0x00, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00,
        ];
        jpeg.extend_from_slice(if progressive {
            &[
                0x00, 0x00, 0x11, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3f, 0x00, 0x22,
                0xff, 0xd9,
            ]
        } else {
            &[0x3f, 0x00, 0x11, 0xff, 0xd9]
        });
        jpeg
    }

    #[test]
    fn separable_resize_matches_2d_area_average() {
        fn ref_2d(pixels: &[u8], sw: usize, sh: usize, ch: usize, nw: usize, nh: usize) -> Vec<u8> {
            let mut out = vec![0u8; nw * nh * ch];
            let sx_scale = sw as f64 / nw as f64;
            let sy_scale = sh as f64 / nh as f64;
            for y in 0..nh {
                let y0 = y as f64 * sy_scale;
                let y1 = (y + 1) as f64 * sy_scale;
                for x in 0..nw {
                    let x0 = x as f64 * sx_scale;
                    let x1 = (x + 1) as f64 * sx_scale;
                    let area = (x1 - x0) * (y1 - y0);
                    for c in 0..ch {
                        let mut sum = 0.0;
                        for sy in (y0.floor() as usize)..(y1.ceil().min(sh as f64) as usize) {
                            let oy = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                            if oy <= 0.0 {
                                continue;
                            }
                            for sx in (x0.floor() as usize)..(x1.ceil().min(sw as f64) as usize) {
                                let ox = ((sx + 1) as f64).min(x1) - (sx as f64).max(x0);
                                if ox <= 0.0 {
                                    continue;
                                }
                                sum += f64::from(pixels[(sy * sw + sx) * ch + c]) * ox * oy;
                            }
                        }
                        out[(y * nw + x) * ch + c] = (sum / area).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            out
        }

        // Exact legacy f64 boundary case: 4x1 -> 3x1 with [0, 2, 0, 0] produces
        // 0.4999999999999999 for the first pixel, which rounds to 0.
        let boundary = [0u8, 2, 0, 0];
        assert_eq!(
            resize_pixels(&boundary, 4, 1, 1, 3, 1, 1_000_000).unwrap(),
            ref_2d(&boundary, 4, 1, 1, 3, 1)
        );
        assert_eq!(
            resize_pixels(&boundary, 4, 1, 1, 3, 1, 1_000_000).unwrap(),
            vec![0, 1, 0]
        );

        // Exact two-axis legacy FP multiplication-order fixture: 4x4 with
        // pixel (1, 1) = 100 resized to 3x3 must preserve (1, 0) = 12 and
        // (0, 1) = 13.
        let mut two_axis = vec![0u8; 16];
        two_axis[5] = 100;
        let expected_two_axis = ref_2d(&two_axis, 4, 4, 1, 3, 3);
        let actual_two_axis = resize_pixels(&two_axis, 4, 4, 1, 3, 3, 1_000_000).unwrap();
        assert_eq!(actual_two_axis, expected_two_axis);
        assert_eq!(actual_two_axis[1], 12);
        assert_eq!(actual_two_axis[3], 13);

        let mut state = 0x4a50_4547_5253_5a31_u64;
        for (sw, sh, nw, nh, ch) in [
            (17, 13, 7, 5, 1),
            (17, 13, 7, 5, 3),
            (20, 12, 10, 12, 3),
            (12, 20, 12, 7, 1),
            (31, 29, 13, 11, 3),
        ] {
            let pixels: Vec<u8> = (0..sw * sh * ch)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    (state >> 56) as u8
                })
                .collect();
            let actual = resize_pixels(
                &pixels, sw as u32, sh as u32, ch as u8, nw as u32, nh as u32, 1_000_000,
            )
            .unwrap();
            let expected = ref_2d(&pixels, sw, sh, ch, nw, nh);
            assert_eq!(
                actual, expected,
                "mismatch for {sw}x{sh}->{nw}x{nh} ch={ch}"
            );
        }
    }

    /// Area resize before the separable rewrite, kept as the parity oracle.
    fn legacy_resize_pixels(
        pixels: &[u8],
        source_width: u32,
        source_height: u32,
        channels: u8,
        next_width: u32,
        next_height: u32,
        max_pixels: u64,
    ) -> Result<Vec<u8>> {
        if source_width == 0 || source_height == 0 {
            return Err("Source dimensions must be non-zero".into());
        }
        if !matches!(channels, 1 | 3) {
            return Err(format!("Unsupported channel count for resize: {channels}").into());
        }
        let sw = source_width as usize;
        let sh = source_height as usize;
        let ch = usize::from(channels);
        let expected_source_len = sw
            .checked_mul(sh)
            .and_then(|value| value.checked_mul(ch))
            .ok_or("Source pixel payload size overflow")?;
        if pixels.len() != expected_source_len {
            return Err(format!(
                "Source pixel payload length {} does not match {}x{}x{}",
                pixels.len(),
                source_width,
                source_height,
                channels
            )
            .into());
        }
        assert_pixel_limit(next_width, next_height, max_pixels)?;
        if next_width > source_width || next_height > source_height {
            return Err("Resized image dimensions cannot exceed source dimensions".into());
        }
        if source_width == next_width && source_height == next_height {
            return Ok(pixels.to_vec());
        }
        let nw = next_width as usize;
        let nh = next_height as usize;
        let output_len = nw
            .checked_mul(nh)
            .and_then(|value| value.checked_mul(ch))
            .ok_or("Resized pixel payload size overflow")?;
        const TILE_X: usize = 256;

        #[derive(Clone, Copy, Default)]
        struct XSpan {
            sx_start: usize,
            sx_end: usize,
            first_ox: f64,
            last_ox: f64,
            span_x: f64,
        }

        let mut output = vec![0u8; output_len];
        let scale_x = sw as f64 / nw as f64;
        let scale_y = sh as f64 / nh as f64;
        let source_row_len = sw * ch;

        let mut x_spans = [XSpan::default(); TILE_X];
        let mut gray_sums = [0.0f64; TILE_X];
        let mut rgb_sums = [[0.0f64; 3]; TILE_X];

        for x_tile in (0..nw).step_by(TILE_X) {
            let tile_len = (nw - x_tile).min(TILE_X);
            for (slot, span) in x_spans[..tile_len].iter_mut().enumerate() {
                let x = x_tile + slot;
                let x0 = x as f64 * scale_x;
                let x1 = (x + 1) as f64 * scale_x;
                let sx_start = x0.floor() as usize;
                let sx_end = x1.ceil().min(sw as f64) as usize;
                let first_ox = if sx_start < sx_end {
                    ((sx_start + 1) as f64).min(x1) - (sx_start as f64).max(x0)
                } else {
                    0.0
                };
                let last_ox = if sx_end > sx_start + 1 {
                    let last = sx_end - 1;
                    ((last + 1) as f64).min(x1) - (last as f64).max(x0)
                } else {
                    0.0
                };
                *span = XSpan {
                    sx_start,
                    sx_end,
                    first_ox,
                    last_ox,
                    span_x: x1 - x0,
                };
            }

            for y in 0..nh {
                let y0 = y as f64 * scale_y;
                let y1 = (y + 1) as f64 * scale_y;
                let sy_start = y0.floor() as usize;
                let sy_end = y1.ceil().min(sh as f64) as usize;
                let span_y = y1 - y0;

                if ch == 1 {
                    gray_sums[..tile_len].fill(0.0);
                    for sy in sy_start..sy_end {
                        let overlap_y = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                        if overlap_y <= 0.0 {
                            continue;
                        }
                        let src_row = &pixels[sy * source_row_len..(sy + 1) * source_row_len];
                        for (sum, span) in
                            gray_sums[..tile_len].iter_mut().zip(&x_spans[..tile_len])
                        {
                            if span.sx_start >= span.sx_end {
                                continue;
                            }
                            if span.first_ox > 0.0 {
                                *sum +=
                                    f64::from(src_row[span.sx_start]) * span.first_ox * overlap_y;
                            }
                            let interior_end = span.sx_end.saturating_sub(1);
                            if span.sx_start + 1 < interior_end {
                                if overlap_y == 1.0 {
                                    for &px in &src_row[span.sx_start + 1..interior_end] {
                                        *sum += f64::from(px);
                                    }
                                } else {
                                    for &px in &src_row[span.sx_start + 1..interior_end] {
                                        *sum += f64::from(px) * overlap_y;
                                    }
                                }
                            }
                            if span.sx_end > span.sx_start + 1 && span.last_ox > 0.0 {
                                *sum +=
                                    f64::from(src_row[span.sx_end - 1]) * span.last_ox * overlap_y;
                            }
                        }
                    }
                    let out_slice = &mut output[y * nw + x_tile..y * nw + x_tile + tile_len];
                    for ((target, &sum), span) in out_slice
                        .iter_mut()
                        .zip(&gray_sums[..tile_len])
                        .zip(&x_spans[..tile_len])
                    {
                        *target = (sum / (span.span_x * span_y)).round().clamp(0.0, 255.0) as u8;
                    }
                } else {
                    rgb_sums[..tile_len].fill([0.0; 3]);
                    for sy in sy_start..sy_end {
                        let overlap_y = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                        if overlap_y <= 0.0 {
                            continue;
                        }
                        let src_row = &pixels[sy * source_row_len..(sy + 1) * source_row_len];
                        for (sums, span) in
                            rgb_sums[..tile_len].iter_mut().zip(&x_spans[..tile_len])
                        {
                            if span.sx_start >= span.sx_end {
                                continue;
                            }
                            if span.first_ox > 0.0 {
                                let base = span.sx_start * 3;
                                sums[0] += f64::from(src_row[base]) * span.first_ox * overlap_y;
                                sums[1] += f64::from(src_row[base + 1]) * span.first_ox * overlap_y;
                                sums[2] += f64::from(src_row[base + 2]) * span.first_ox * overlap_y;
                            }
                            let interior_end = span.sx_end.saturating_sub(1);
                            if span.sx_start + 1 < interior_end {
                                let interior = &src_row[(span.sx_start + 1) * 3..interior_end * 3];
                                if overlap_y == 1.0 {
                                    for px in interior.chunks_exact(3) {
                                        sums[0] += f64::from(px[0]);
                                        sums[1] += f64::from(px[1]);
                                        sums[2] += f64::from(px[2]);
                                    }
                                } else {
                                    for px in interior.chunks_exact(3) {
                                        sums[0] += f64::from(px[0]) * overlap_y;
                                        sums[1] += f64::from(px[1]) * overlap_y;
                                        sums[2] += f64::from(px[2]) * overlap_y;
                                    }
                                }
                            }
                            if span.sx_end > span.sx_start + 1 && span.last_ox > 0.0 {
                                let base = (span.sx_end - 1) * 3;
                                sums[0] += f64::from(src_row[base]) * span.last_ox * overlap_y;
                                sums[1] += f64::from(src_row[base + 1]) * span.last_ox * overlap_y;
                                sums[2] += f64::from(src_row[base + 2]) * span.last_ox * overlap_y;
                            }
                        }
                    }
                    let out_slice =
                        &mut output[(y * nw + x_tile) * 3..(y * nw + x_tile + tile_len) * 3];
                    for ((target, sums), span) in out_slice
                        .chunks_exact_mut(3)
                        .zip(&rgb_sums[..tile_len])
                        .zip(&x_spans[..tile_len])
                    {
                        let area = span.span_x * span_y;
                        target[0] = (sums[0] / area).round().clamp(0.0, 255.0) as u8;
                        target[1] = (sums[1] / area).round().clamp(0.0, 255.0) as u8;
                        target[2] = (sums[2] / area).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        Ok(output)
    }

    const COLOR_SCAN: &[u8] = include_bytes!("../tests/fixtures/color-page-scan.jpg");
    const TEXT_SCAN: &[u8] =
        include_bytes!("../../../tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg");

    fn decode_scan(bytes: &[u8], color_space: ColorSpace) -> (Vec<u8>, u32, u32) {
        let mut decoder = JpegDecoder::new_with_options(
            Cursor::new(bytes),
            DecoderOptions::default().jpeg_set_out_colorspace(color_space),
        );
        let pixels = decoder.decode().unwrap();
        let (width, height) = decoder.dimensions().unwrap();
        (pixels, width as u32, height as u32)
    }

    #[test]
    fn separable_resize_matches_the_previous_area_average_on_real_scans() {
        let color = decode_scan(COLOR_SCAN, ColorSpace::RGB);
        let gray = decode_scan(TEXT_SCAN, ColorSpace::Luma);
        // Summing each source row once before weighting it changes the float
        // rounding order: a sample may land one level off on a tie.
        for ((pixels, width, height), channels) in [(&color, 3u8), (&gray, 1u8)] {
            for (num, den) in [(1, 1), (999, 1000), (2, 3), (1, 2), (3, 7), (1, 3), (1, 8)] {
                let next_width = (*width * num / den).max(1);
                let next_height = (*height * num / den).max(1);
                let actual = resize_pixels(
                    pixels,
                    *width,
                    *height,
                    channels,
                    next_width,
                    next_height,
                    u64::MAX,
                )
                .unwrap();
                let expected = legacy_resize_pixels(
                    pixels,
                    *width,
                    *height,
                    channels,
                    next_width,
                    next_height,
                    u64::MAX,
                )
                .unwrap();
                assert_eq!(actual.len(), expected.len());
                let differing = actual
                    .iter()
                    .zip(&expected)
                    .filter(|(a, b)| a.abs_diff(**b) > 0)
                    .count();
                let case = format!("{channels} channels at {num}/{den}");
                assert!(
                    actual
                        .iter()
                        .zip(&expected)
                        .all(|(a, b)| a.abs_diff(*b) <= 1),
                    "{case}"
                );
                assert!(differing * 1000 <= actual.len(), "{case}: {differing}");
            }
        }
    }

    #[test]
    fn gray_recompression_of_a_ycbcr_scan_keeps_the_rgb_luma() {
        let metadata = parse_jpeg_metadata(COLOR_SCAN).unwrap();
        let (luma, channels) = decode_for_recompress(COLOR_SCAN, &metadata, true).unwrap();
        assert_eq!(channels, 1);
        let (rgb, width, height) = decode_scan(COLOR_SCAN, ColorSpace::RGB);
        // The JPEG's own Y channel is the BT.601 luma of its RGB decode up to
        // rounding: a few clamped saturated pixels differ at full size, and a
        // resized RGB image rounds twice, once per channel and once for luma.
        for (num, den, identical_per_mille) in [(1, 1, 999), (1, 2, 900), (1, 3, 900)] {
            let (next_width, next_height) = (width * num / den, height * num / den);
            let actual =
                resize_pixels(&luma, width, height, 1, next_width, next_height, u64::MAX).unwrap();
            let expected = rgb_to_luma(
                &resize_pixels(&rgb, width, height, 3, next_width, next_height, u64::MAX).unwrap(),
            );
            let differences: Vec<u8> = actual
                .iter()
                .zip(&expected)
                .map(|(a, b)| a.abs_diff(*b))
                .collect();
            let identical = differences
                .iter()
                .filter(|&&difference| difference == 0)
                .count();
            let total: usize = differences
                .iter()
                .map(|&difference| usize::from(difference))
                .sum();
            assert!(
                differences.iter().all(|&difference| difference <= 3),
                "{num}/{den}"
            );
            assert!(
                identical * 1000 >= differences.len() * identical_per_mille,
                "{num}/{den}"
            );
            assert!(
                total * 10 <= differences.len(),
                "{num}/{den}: mean above 0.1"
            );
        }

        // A color JPEG stored as RGB, without JFIF and with its components
        // named R, G and B as jpegli writes them, keeps the RGB decode and
        // BT.601 luma.
        let jfif_end = 4 + usize::from(read_u16_be(COLOR_SCAN, 4).unwrap());
        assert_eq!(COLOR_SCAN[3], JPEG_APP0_MARKER);
        let mut raw_rgb = [&COLOR_SCAN[..2], &COLOR_SCAN[jfif_end..]].concat();
        let mut offset = 2;
        while offset + 4 <= raw_rgb.len() {
            let marker = raw_rgb[offset + 1];
            let length = usize::from(u16::from_be_bytes([
                raw_rgb[offset + 2],
                raw_rgb[offset + 3],
            ]));
            let (count_at, stride) = match marker {
                0xc0..=0xc2 => (offset + 9, 3),
                JPEG_START_OF_SCAN_MARKER => (offset + 4, 2),
                _ => {
                    offset += 2 + length;
                    continue;
                }
            };
            for (component, name) in [b'R', b'G', b'B'].into_iter().enumerate() {
                raw_rgb[count_at + 1 + component * stride] = name;
            }
            if marker == JPEG_START_OF_SCAN_MARKER {
                break;
            }
            offset += 2 + length;
        }
        let raw_metadata = parse_jpeg_metadata(&raw_rgb).unwrap();
        assert_eq!(
            decode_for_recompress(&raw_rgb, &raw_metadata, true)
                .unwrap()
                .1,
            3
        );
        let recompressed =
            recompress_jpeg_with_options(&raw_rgb, width / 2, height / 2, 75, u64::MAX, true)
                .unwrap();
        assert!(recompressed.grayscale);
        assert_eq!(
            parse_jpeg_metadata(&recompressed.data).unwrap().components,
            1
        );
    }
}
