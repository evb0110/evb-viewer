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
            if let Some(value) = exif_orientation(&bytes[offset + 2..segment_end]) {
                orientation = value;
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
        dpi,
    })
}

// APP1 may hold XMP instead. Read only IFD0 and never follow Exif subdirectory offsets.
fn exif_orientation(payload: &[u8]) -> Option<u16> {
    let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
    let offset = tiff.get(4..8)?.try_into().ok()?;
    let (ifd, read): (u32, fn([u8; 2]) -> u16) = match tiff.get(..4)? {
        b"II*\0" => (u32::from_le_bytes(offset), u16::from_le_bytes),
        b"MM\0*" => (u32::from_be_bytes(offset), u16::from_be_bytes),
        _ => return None,
    };
    if ifd < 8 {
        return None;
    }
    let directory = tiff.get(ifd as usize..)?;
    let count = read(directory.get(..2)?.try_into().ok()?);
    for entry in directory[2..].chunks_exact(12).take(usize::from(count)) {
        if read([entry[0], entry[1]]) == 0x112 {
            let value = read([entry[8], entry[9]]);
            return Some(if (1..=8).contains(&value) { value } else { 1 });
        }
    }
    Some(1)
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
            let mut grayscale = Vec::with_capacity(total_pixels);
            for pixel in pixels.chunks_exact(3).take(total_pixels) {
                grayscale.push(pixel[0]);
            }
            (Cow::Owned(grayscale), ColorType::Luma, "DeviceGray")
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

    #[derive(Clone, Copy)]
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
    let dst_row_len = nw * ch;

    let mut x_spans = Vec::with_capacity(nw);
    for x in 0..nw {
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
        x_spans.push(XSpan {
            sx_start,
            sx_end,
            first_ox,
            last_ox,
            span_x: x1 - x0,
        });
    }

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
        let sy_end = y1.ceil().min(sh as f64) as usize;
        let span_y = y1 - y0;

        v_row.fill(0.0);
        for sy in sy_start..sy_end {
            let overlap_y = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
            if overlap_y <= 0.0 {
                continue;
            }
            if cached_sy != Some(sy) {
                let src_row = &pixels[sy * source_row_len..(sy + 1) * source_row_len];
                if ch == 1 {
                    for (dst, span) in h_row.iter_mut().zip(&x_spans) {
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
                            let mut interior_sum = 0u64;
                            for &px in &src_row[span.sx_start + 1..interior_end] {
                                interior_sum += u64::from(px);
                            }
                            sum += interior_sum as f64;
                        }
                        if span.sx_end > span.sx_start + 1 && span.last_ox > 0.0 {
                            sum += f64::from(src_row[span.sx_end - 1]) * span.last_ox;
                        }
                        *dst = sum;
                    }
                } else {
                    for (dst, span) in h_row.chunks_exact_mut(3).zip(&x_spans) {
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
                            let (mut i0, mut i1, mut i2) = (0u64, 0u64, 0u64);
                            for px in interior.chunks_exact(3) {
                                i0 += u64::from(px[0]);
                                i1 += u64::from(px[1]);
                                i2 += u64::from(px[2]);
                            }
                            s0 += i0 as f64;
                            s1 += i1 as f64;
                            s2 += i2 as f64;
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
                cached_sy = Some(sy);
            }
            if overlap_y == 1.0 {
                for (v, &h) in v_row.iter_mut().zip(&h_row) {
                    *v += h;
                }
            } else {
                for (v, &h) in v_row.iter_mut().zip(&h_row) {
                    *v += h * overlap_y;
                }
            }
        }

        let out_row = &mut output[y * dst_row_len..(y + 1) * dst_row_len];
        if ch == 1 {
            for ((target, &sum), span) in out_row.iter_mut().zip(&v_row).zip(&x_spans) {
                *target = (sum / (span.span_x * span_y)).round().clamp(0.0, 255.0) as u8;
            }
        } else {
            for ((target, sums), span) in out_row
                .chunks_exact_mut(3)
                .zip(v_row.chunks_exact(3))
                .zip(&x_spans)
            {
                let area = span.span_x * span_y;
                target[0] = (sums[0] / area).round().clamp(0.0, 255.0) as u8;
                target[1] = (sums[1] / area).round().clamp(0.0, 255.0) as u8;
                target[2] = (sums[2] / area).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(output)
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
    pixels
        .chunks_exact(3)
        .map(|pixel| {
            let luma =
                299 * u32::from(pixel[0]) + 587 * u32::from(pixel[1]) + 114 * u32::from(pixel[2]);
            ((luma + 500) / 1000) as u8
        })
        .collect()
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

fn read_jpeg_marker(bytes: &[u8], offset: &mut usize) -> Result<u8> {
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

fn read_marker_after_scan(bytes: &[u8], offset: &mut usize) -> Result<u8> {
    loop {
        while bytes.get(*offset).is_some_and(|byte| *byte != 0xFF) {
            *offset += 1;
        }
        if *offset >= bytes.len() {
            return Err("JPEG scan is missing an EOI marker".into());
        }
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
    fn parses_eight_bit_jpeg_sof_precision() {
        let metadata = parse_jpeg_metadata(&jpeg_with_sof_precision(8)).unwrap();

        assert_eq!(metadata.width, 2);
        assert_eq!(metadata.height, 1);
        assert_eq!(metadata.components, 1);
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
