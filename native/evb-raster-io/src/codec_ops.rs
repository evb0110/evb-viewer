use std::io::Cursor;

use crc32fast::Hasher;
use png::{
    text_metadata::TEXtChunk, BitDepth, ColorType as PngCrateColorType, Compression, Decoder,
    Encoder, Filter, Limits as PngLimits, PixelDimensions, Transformations, Unit,
};
use tiff::{
    decoder::{
        ifd::Value as TiffValue, Decoder as TiffDecoder, DecodingResult, Limits as TiffLimits,
    },
    encoder::{colortype as tiff_colortype, Rational, TiffEncoder},
    tags::{ExtraSamples, ResolutionUnit, Tag},
    ColorType as TiffColorType,
};

use crate::RasterError;

const MAX_CODEC_DIMENSION: u32 = 65_535;
const MAX_CODEC_PIXELS: u64 = 100_000_000;
const MAX_CODEC_BUFFER_BYTES: usize = 256 * 1024 * 1024;
const MAX_TIFF_PAGES: usize = 4_096;

const PNG_FLAG_HAS_RESOLUTION: u8 = 1 << 0;
const PNG_FLAG_HAS_PALETTE: u8 = 1 << 1;
const PNG_FLAG_PALETTE_HAS_ALPHA: u8 = 1 << 2;
const PNG_ENCODE_FLAG_FAST: u8 = 1 << 1;

const ENCODE_PNG_HEADER_BYTES: usize = 20;
const ENCODE_TIFF_HEADER_BYTES: usize = 20;

fn read_u16_le(bytes: &[u8], offset: usize, label: &str) -> Result<u16, RasterError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| RasterError::invalid(format!("{label} is truncated")))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize, label: &str) -> Result<u32, RasterError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| RasterError::invalid(format!("{label} is truncated")))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn png_color_type_to_u8(color_type: PngCrateColorType) -> u8 {
    match color_type {
        PngCrateColorType::Grayscale => 0,
        PngCrateColorType::Rgb => 2,
        PngCrateColorType::Indexed => 3,
        PngCrateColorType::GrayscaleAlpha => 4,
        PngCrateColorType::Rgba => 6,
    }
}

fn png_color_type_from_u8(value: u8) -> Result<PngCrateColorType, RasterError> {
    match value {
        0 => Ok(PngCrateColorType::Grayscale),
        2 => Ok(PngCrateColorType::Rgb),
        3 => Ok(PngCrateColorType::Indexed),
        4 => Ok(PngCrateColorType::GrayscaleAlpha),
        6 => Ok(PngCrateColorType::Rgba),
        _ => Err(RasterError::invalid(format!(
            "Unsupported PNG color type: {value}"
        ))),
    }
}

fn png_channels(color_type: PngCrateColorType) -> u8 {
    match color_type {
        PngCrateColorType::Grayscale | PngCrateColorType::Indexed => 1,
        PngCrateColorType::GrayscaleAlpha => 2,
        PngCrateColorType::Rgb => 3,
        PngCrateColorType::Rgba => 4,
    }
}

fn png_bit_depth_to_u8(bit_depth: BitDepth) -> u8 {
    match bit_depth {
        BitDepth::One => 1,
        BitDepth::Two => 2,
        BitDepth::Four => 4,
        BitDepth::Eight => 8,
        BitDepth::Sixteen => 16,
    }
}

fn png_bit_depth_from_u8(value: u8) -> Result<BitDepth, RasterError> {
    match value {
        1 => Ok(BitDepth::One),
        2 => Ok(BitDepth::Two),
        4 => Ok(BitDepth::Four),
        8 => Ok(BitDepth::Eight),
        16 => Ok(BitDepth::Sixteen),
        _ => Err(RasterError::invalid(format!(
            "Unsupported PNG bit depth: {value}"
        ))),
    }
}

fn verify_all_png_chunk_crcs(bytes: &[u8]) -> Result<(), RasterError> {
    if bytes.get(..8) != Some(b"\x89PNG\r\n\x1a\n") {
        return Err(RasterError::invalid("Invalid PNG signature"));
    }
    let mut offset = 8usize;
    while offset < bytes.len() {
        let len_bytes = bytes
            .get(offset..offset + 4)
            .ok_or_else(|| RasterError::invalid("Truncated PNG chunk header"))?;
        let length =
            u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let data_end = offset
            .checked_add(8)
            .and_then(|v| v.checked_add(length))
            .ok_or_else(|| RasterError::invalid("PNG chunk length overflow"))?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or_else(|| RasterError::invalid("PNG chunk CRC overflow"))?;
        if crc_end > bytes.len() {
            return Err(RasterError::invalid("Truncated PNG chunk payload"));
        }
        let mut hasher = Hasher::new();
        hasher.update(&bytes[offset + 4..data_end]);
        let actual_crc = hasher.finalize();
        let expected_crc = u32::from_be_bytes([
            bytes[data_end],
            bytes[data_end + 1],
            bytes[data_end + 2],
            bytes[data_end + 3],
        ]);
        if actual_crc != expected_crc {
            return Err(RasterError::invalid(format!(
                "PNG chunk CRC mismatch at offset {offset}"
            )));
        }
        let is_iend = &bytes[offset + 4..offset + 8] == b"IEND";
        offset = crc_end;
        if is_iend {
            break;
        }
    }
    Ok(())
}

/// Decodes a PNG preserving its exact bit depth (1/2/4/8/16), channels,
/// indexed palette (+ tRNS alpha), pHYs resolution, and tEXt metadata.
/// 16-bit samples are emitted in little-endian byte order for JS `Uint16Array`.
pub(crate) fn decode_png_op(payload: &[u8]) -> Result<Vec<u8>, RasterError> {
    if payload.is_empty() {
        return Err(RasterError::invalid("PNG decode payload is empty"));
    }
    verify_all_png_chunk_crcs(payload)?;
    let mut decoder = Decoder::new_with_limits(
        Cursor::new(payload),
        PngLimits {
            bytes: MAX_CODEC_BUFFER_BYTES,
        },
    );
    decoder.set_transformations(Transformations::IDENTITY);
    let mut reader = decoder
        .read_info()
        .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?;

    let info = reader.info();
    let width = info.width;
    let height = info.height;
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("PNG dimensions must be non-zero"));
    }
    if width > MAX_CODEC_DIMENSION
        || height > MAX_CODEC_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_CODEC_PIXELS
    {
        return Err(RasterError::too_large(format!(
            "PNG dimensions exceed guardrails: {width}x{height}"
        )));
    }
    let depth = png_bit_depth_to_u8(info.bit_depth);
    let color_type = info.color_type;
    let channels = png_channels(color_type);
    let color_type_u8 = png_color_type_to_u8(color_type);

    let (has_resolution, res_x, res_y, res_unit) = match info.pixel_dims {
        Some(PixelDimensions { xppu, yppu, unit }) => (
            true,
            xppu,
            yppu,
            match unit {
                Unit::Meter => 1u8,
                Unit::Unspecified => 0u8,
            },
        ),
        None => (false, 0, 0, 0),
    };

    let (palette_entries, palette_has_alpha, palette_bytes) =
        if matches!(color_type, PngCrateColorType::Indexed) {
            let plte = info
                .palette
                .as_deref()
                .ok_or_else(|| RasterError::invalid("Indexed PNG is missing a PLTE chunk"))?;
            if plte.len() % 3 != 0 {
                return Err(RasterError::invalid(
                    "Indexed PNG PLTE chunk length is not a multiple of 3",
                ));
            }
            let count = plte.len() / 3;
            let trns = info.trns.as_deref();
            let has_alpha = trns.is_some();
            let mut bytes = Vec::with_capacity(count * if has_alpha { 4 } else { 3 });
            for (index, rgb) in plte.chunks_exact(3).enumerate() {
                bytes.extend_from_slice(rgb);
                if let Some(alpha_table) = trns {
                    bytes.push(alpha_table.get(index).copied().unwrap_or(255));
                }
            }
            let count_u16 = u16::try_from(count)
                .map_err(|_| RasterError::invalid("PNG palette entry count overflow"))?;
            (count_u16, has_alpha, bytes)
        } else {
            (0u16, false, Vec::new())
        };

    let output_size = reader
        .output_buffer_size()
        .ok_or_else(|| RasterError::too_large("PNG decoded image size overflow"))?;
    if output_size > MAX_CODEC_BUFFER_BYTES {
        return Err(RasterError::too_large(
            "PNG decoded buffer exceeds admission ceiling",
        ));
    }
    let mut pixel_bytes = vec![0u8; output_size];
    let frame = reader
        .next_frame(&mut pixel_bytes)
        .map_err(|error| RasterError::invalid(format!("PNG decode failed: {error}")))?;
    pixel_bytes.truncate(frame.buffer_size());
    reader
        .finish()
        .map_err(|error| RasterError::invalid(format!("PNG trailing chunks failed: {error}")))?;

    let text_entries: Vec<(Vec<u8>, Vec<u8>)> = reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .map(|chunk| {
            (
                chunk.keyword.as_bytes().to_vec(),
                chunk.text.as_bytes().to_vec(),
            )
        })
        .collect();

    if depth == 16 {
        for sample in pixel_bytes.chunks_exact_mut(2) {
            sample.swap(0, 1);
        }
    }

    let mut flags = 0u8;
    if has_resolution {
        flags |= PNG_FLAG_HAS_RESOLUTION;
    }
    if matches!(color_type, PngCrateColorType::Indexed) {
        flags |= PNG_FLAG_HAS_PALETTE;
    }
    if palette_has_alpha {
        flags |= PNG_FLAG_PALETTE_HAS_ALPHA;
    }

    let data_byte_len = u32::try_from(pixel_bytes.len())
        .map_err(|_| RasterError::too_large("PNG pixel payload exceeds u32"))?;
    let text_count = u32::try_from(text_entries.len())
        .map_err(|_| RasterError::too_large("PNG text chunk count exceeds u32"))?;
    let text_bytes_len: usize = text_entries
        .iter()
        .map(|(k, v)| 8 + k.len() + v.len())
        .sum();

    let mut out = Vec::with_capacity(32 + palette_bytes.len() + pixel_bytes.len() + text_bytes_len);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(depth);
    out.push(channels);
    out.push(color_type_u8);
    out.push(flags);
    out.extend_from_slice(&res_x.to_le_bytes());
    out.extend_from_slice(&res_y.to_le_bytes());
    out.push(res_unit);
    out.push(0);
    out.extend_from_slice(&palette_entries.to_le_bytes());
    out.extend_from_slice(&data_byte_len.to_le_bytes());
    out.extend_from_slice(&text_count.to_le_bytes());
    out.extend_from_slice(&palette_bytes);
    out.extend_from_slice(&pixel_bytes);
    for (key, val) in text_entries {
        let key_len = u32::try_from(key.len())
            .map_err(|_| RasterError::too_large("PNG text keyword exceeds u32"))?;
        let val_len = u32::try_from(val.len())
            .map_err(|_| RasterError::too_large("PNG text value exceeds u32"))?;
        out.extend_from_slice(&key_len.to_le_bytes());
        out.extend_from_slice(&key);
        out.extend_from_slice(&val_len.to_le_bytes());
        out.extend_from_slice(&val);
    }
    Ok(out)
}

/// Encodes a PNG across bit depths (1/2/4/8/16), color types (Gray, RGB,
/// Indexed + optional tRNS, GrayAlpha, RGBA), optional pHYs resolution, and
/// optional tEXt chunks (written after IDAT).
pub(crate) fn encode_png_op(
    width: u32,
    height: u32,
    reserved: u16,
    payload: &[u8],
) -> Result<Vec<u8>, RasterError> {
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("PNG dimensions must be non-zero"));
    }
    if width > MAX_CODEC_DIMENSION
        || height > MAX_CODEC_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_CODEC_PIXELS
    {
        return Err(RasterError::too_large(format!(
            "PNG dimensions exceed guardrails: {width}x{height}"
        )));
    }
    if payload.len() < ENCODE_PNG_HEADER_BYTES {
        return Err(RasterError::invalid("PNG encode header is truncated"));
    }
    let requested_channels = (reserved & 0xff) as u8;
    let requested_depth = ((reserved >> 8) & 0xff) as u8;
    let color_type = png_color_type_from_u8(payload[0])?;
    let bit_depth = png_bit_depth_from_u8(requested_depth)?;
    if requested_channels != png_channels(color_type) {
        return Err(RasterError::invalid(format!(
            "PNG encode channels {requested_channels} do not match color type {}",
            payload[0]
        )));
    }
    let flags = payload[1];
    let has_resolution = (flags & PNG_FLAG_HAS_RESOLUTION) != 0;
    let fast_compression = (flags & PNG_ENCODE_FLAG_FAST) != 0;
    let palette_has_alpha = (flags & PNG_FLAG_PALETTE_HAS_ALPHA) != 0;
    let palette_entries = usize::from(read_u16_le(payload, 2, "PNG encode header")?);
    let res_x = read_u32_le(payload, 4, "PNG encode header")?;
    let res_y = read_u32_le(payload, 8, "PNG encode header")?;
    let res_unit = payload[12];
    let text_count = usize::from(read_u16_le(payload, 14, "PNG encode header")?);
    let data_byte_len = read_u32_le(payload, 16, "PNG encode header")? as usize;

    let mut cursor = ENCODE_PNG_HEADER_BYTES;
    let palette_stride = if palette_has_alpha { 4 } else { 3 };
    let palette_bytes_len = palette_entries
        .checked_mul(palette_stride)
        .ok_or_else(|| RasterError::invalid("PNG palette length overflow"))?;
    let palette_slice = payload
        .get(cursor..cursor + palette_bytes_len)
        .ok_or_else(|| RasterError::invalid("PNG encode palette is truncated"))?;
    cursor += palette_bytes_len;

    let pixel_slice = payload
        .get(cursor..cursor + data_byte_len)
        .ok_or_else(|| RasterError::invalid("PNG encode pixel payload is truncated"))?;
    cursor += data_byte_len;

    let mut text_chunks = Vec::with_capacity(text_count);
    for _ in 0..text_count {
        let key_len = read_u32_le(payload, cursor, "PNG text keyword length")? as usize;
        cursor += 4;
        let key_bytes = payload
            .get(cursor..cursor + key_len)
            .ok_or_else(|| RasterError::invalid("PNG text keyword is truncated"))?;
        cursor += key_len;
        let val_len = read_u32_le(payload, cursor, "PNG text value length")? as usize;
        cursor += 4;
        let val_bytes = payload
            .get(cursor..cursor + val_len)
            .ok_or_else(|| RasterError::invalid("PNG text value is truncated"))?;
        cursor += val_len;
        let key = String::from_utf8(key_bytes.to_vec())
            .map_err(|_| RasterError::invalid("PNG text keyword must be UTF-8"))?;
        let val = String::from_utf8(val_bytes.to_vec())
            .map_err(|_| RasterError::invalid("PNG text value must be UTF-8"))?;
        text_chunks.push((key, val));
    }

    let mut output = Vec::new();
    {
        let mut encoder = Encoder::new(&mut output, width, height);
        encoder.set_color(color_type);
        encoder.set_depth(bit_depth);
        encoder.set_compression(if fast_compression {
            Compression::Fast
        } else {
            Compression::Balanced
        });
        encoder.set_filter(Filter::NoFilter);
        if has_resolution {
            encoder.set_pixel_dims(Some(PixelDimensions {
                xppu: res_x,
                yppu: res_y,
                unit: if res_unit == 1 {
                    Unit::Meter
                } else {
                    Unit::Unspecified
                },
            }));
        }
        if matches!(color_type, PngCrateColorType::Indexed) {
            if palette_entries == 0 {
                return Err(RasterError::invalid(
                    "Indexed PNG encode requires a non-empty palette",
                ));
            }
            let mut plte = Vec::with_capacity(palette_entries * 3);
            let mut trns = if palette_has_alpha {
                Vec::with_capacity(palette_entries)
            } else {
                Vec::new()
            };
            for entry in palette_slice.chunks_exact(palette_stride) {
                plte.extend_from_slice(&entry[..3]);
                if palette_has_alpha {
                    trns.push(entry[3]);
                }
            }
            encoder.set_palette(plte);
            if palette_has_alpha {
                encoder.set_trns(trns);
            }
        }
        let mut writer = encoder
            .write_header()
            .map_err(|error| RasterError::invalid(format!("PNG encode header failed: {error}")))?;
        if requested_depth == 16 {
            if pixel_slice.len() % 2 != 0 {
                return Err(RasterError::invalid(
                    "16-bit PNG pixel payload must have even byte length",
                ));
            }
            let mut be_pixels = pixel_slice.to_vec();
            for sample in be_pixels.chunks_exact_mut(2) {
                sample.swap(0, 1);
            }
            writer.write_image_data(&be_pixels).map_err(|error| {
                RasterError::invalid(format!("PNG encode data failed: {error}"))
            })?;
        } else {
            writer.write_image_data(pixel_slice).map_err(|error| {
                RasterError::invalid(format!("PNG encode data failed: {error}"))
            })?;
        }
        for (key, val) in text_chunks {
            writer
                .write_text_chunk(&TEXtChunk::new(key, val))
                .map_err(|error| RasterError::invalid(format!("PNG text chunk failed: {error}")))?;
        }
        writer
            .finish()
            .map_err(|error| RasterError::invalid(format!("PNG encode finish failed: {error}")))?;
    }
    Ok(output)
}

fn tag_u16<R: std::io::Read + std::io::Seek>(
    decoder: &mut TiffDecoder<R>,
    tag: Tag,
) -> Option<u16> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u32().ok())
        .and_then(|v| u16::try_from(v).ok())
}

fn tag_u32<R: std::io::Read + std::io::Seek>(
    decoder: &mut TiffDecoder<R>,
    tag: Tag,
) -> Option<u32> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u32().ok())
}

fn tag_u32_vec<R: std::io::Read + std::io::Seek>(
    decoder: &mut TiffDecoder<R>,
    tag: Tag,
) -> Vec<u32> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u32_vec().ok())
        .unwrap_or_default()
}

fn tag_u16_vec<R: std::io::Read + std::io::Seek>(
    decoder: &mut TiffDecoder<R>,
    tag: Tag,
) -> Vec<u16> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u16_vec().ok())
        .unwrap_or_default()
}

fn tag_rational<R: std::io::Read + std::io::Seek>(
    decoder: &mut TiffDecoder<R>,
    tag: Tag,
) -> Option<(u32, u32)> {
    match decoder.get_tag(tag).ok()? {
        TiffValue::Rational(n, d) => Some((n, d)),
        TiffValue::List(values) => match values.first()? {
            TiffValue::Rational(n, d) => Some((*n, *d)),
            _ => None,
        },
        other => other.into_u32().ok().map(|n| (n, 1)),
    }
}

fn expand_packed_subbyte(
    src: &[u8],
    width: usize,
    height: usize,
    bits: u8,
) -> Result<Vec<u8>, RasterError> {
    let bits_usize = usize::from(bits);
    let mask = (1u16 << bits_usize) - 1;
    let row_bytes = (width * bits_usize).div_ceil(8);
    if src.len() < row_bytes * height {
        return Err(RasterError::invalid(
            "TIFF sub-byte pixel buffer is truncated",
        ));
    }
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        let row = &src[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..width {
            let bit_offset = x * bits_usize;
            let byte = row[bit_offset / 8];
            let shift = 8 - bits_usize - (bit_offset % 8);
            let value = ((u16::from(byte) >> shift) & mask) as u8;
            out.push(value);
        }
    }
    Ok(out)
}

fn tiff_result_to_rgba8(
    width: usize,
    height: usize,
    color_type: TiffColorType,
    result: DecodingResult,
    color_map: Option<&[u16]>,
) -> Result<Vec<u8>, RasterError> {
    let pixels = width
        .checked_mul(height)
        .ok_or_else(|| RasterError::too_large("TIFF pixel count overflow"))?;
    let mut rgba = vec![0u8; pixels * 4];
    match (color_type, result) {
        (TiffColorType::RGBA(8), DecodingResult::U8(data)) => {
            if data.len() < pixels * 4 {
                return Err(RasterError::invalid("TIFF RGBA8 buffer is truncated"));
            }
            rgba.copy_from_slice(&data[..pixels * 4]);
        }
        (TiffColorType::RGBA(16), DecodingResult::U16(data)) => {
            if data.len() < pixels * 4 {
                return Err(RasterError::invalid("TIFF RGBA16 buffer is truncated"));
            }
            for (dst, src) in rgba.chunks_exact_mut(4).zip(data.chunks_exact(4)) {
                dst[0] = (src[0] >> 8) as u8;
                dst[1] = (src[1] >> 8) as u8;
                dst[2] = (src[2] >> 8) as u8;
                dst[3] = (src[3] >> 8) as u8;
            }
        }
        (TiffColorType::RGB(8), DecodingResult::U8(data)) => {
            if data.len() < pixels * 3 {
                return Err(RasterError::invalid("TIFF RGB8 buffer is truncated"));
            }
            for (dst, src) in rgba.chunks_exact_mut(4).zip(data.chunks_exact(3)) {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
        }
        (TiffColorType::RGB(16), DecodingResult::U16(data)) => {
            if data.len() < pixels * 3 {
                return Err(RasterError::invalid("TIFF RGB16 buffer is truncated"));
            }
            for (dst, src) in rgba.chunks_exact_mut(4).zip(data.chunks_exact(3)) {
                dst[0] = (src[0] >> 8) as u8;
                dst[1] = (src[1] >> 8) as u8;
                dst[2] = (src[2] >> 8) as u8;
                dst[3] = 255;
            }
        }
        (TiffColorType::Gray(8), DecodingResult::U8(data)) => {
            if data.len() < pixels {
                return Err(RasterError::invalid("TIFF Gray8 buffer is truncated"));
            }
            for (dst, &g) in rgba.chunks_exact_mut(4).zip(data.iter()) {
                dst[0] = g;
                dst[1] = g;
                dst[2] = g;
                dst[3] = 255;
            }
        }
        (TiffColorType::Gray(16), DecodingResult::U16(data)) => {
            if data.len() < pixels {
                return Err(RasterError::invalid("TIFF Gray16 buffer is truncated"));
            }
            for (dst, &g) in rgba.chunks_exact_mut(4).zip(data.iter()) {
                let v = (g >> 8) as u8;
                dst[0] = v;
                dst[1] = v;
                dst[2] = v;
                dst[3] = 255;
            }
        }
        (TiffColorType::Gray(bits @ (1 | 2 | 4)), DecodingResult::U8(data)) => {
            let unpacked = expand_packed_subbyte(&data, width, height, bits)?;
            let max_val = ((1u16 << bits) - 1) as u32;
            for (dst, &sample) in rgba.chunks_exact_mut(4).zip(unpacked.iter()) {
                let v = ((u32::from(sample) * 255 + max_val / 2) / max_val) as u8;
                dst[0] = v;
                dst[1] = v;
                dst[2] = v;
                dst[3] = 255;
            }
        }
        (TiffColorType::GrayA(8), DecodingResult::U8(data)) => {
            if data.len() < pixels * 2 {
                return Err(RasterError::invalid("TIFF GrayA8 buffer is truncated"));
            }
            for (dst, src) in rgba.chunks_exact_mut(4).zip(data.chunks_exact(2)) {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
        }
        (TiffColorType::GrayA(16), DecodingResult::U16(data)) => {
            if data.len() < pixels * 2 {
                return Err(RasterError::invalid("TIFF GrayA16 buffer is truncated"));
            }
            for (dst, src) in rgba.chunks_exact_mut(4).zip(data.chunks_exact(2)) {
                let g = (src[0] >> 8) as u8;
                dst[0] = g;
                dst[1] = g;
                dst[2] = g;
                dst[3] = (src[1] >> 8) as u8;
            }
        }
        (TiffColorType::Palette(bits @ (1 | 2 | 4 | 8)), DecodingResult::U8(data)) => {
            let map = color_map
                .ok_or_else(|| RasterError::invalid("Palette TIFF is missing ColorMap tag"))?;
            let entry_count = map.len() / 3;
            let indices = if bits == 8 {
                data
            } else {
                expand_packed_subbyte(&data, width, height, bits)?
            };
            for (dst, &idx) in rgba.chunks_exact_mut(4).zip(indices.iter()) {
                let i = usize::from(idx);
                if i < entry_count {
                    dst[0] = (map[i] >> 8) as u8;
                    dst[1] = (map[entry_count + i] >> 8) as u8;
                    dst[2] = (map[entry_count * 2 + i] >> 8) as u8;
                }
                dst[3] = 255;
            }
        }
        (TiffColorType::CMYK(8), DecodingResult::U8(data)) => {
            if data.len() < pixels * 4 {
                return Err(RasterError::invalid("TIFF CMYK8 buffer is truncated"));
            }
            for (dst, src) in rgba.chunks_exact_mut(4).zip(data.chunks_exact(4)) {
                let inv_k = 255 - u32::from(src[3]);
                dst[0] = (((255 - u32::from(src[0])) * inv_k + 127) / 255) as u8;
                dst[1] = (((255 - u32::from(src[1])) * inv_k + 127) / 255) as u8;
                dst[2] = (((255 - u32::from(src[2])) * inv_k + 127) / 255) as u8;
                dst[3] = 255;
            }
        }
        (other, _) => {
            return Err(RasterError::invalid(format!(
                "Unsupported TIFF color type: {other:?}"
            )));
        }
    }
    Ok(rgba)
}

/// Decodes all IFDs of a classic or BigTIFF file into tag metadata and RGBA8 pixels.
pub(crate) fn decode_tiff_op(payload: &[u8]) -> Result<Vec<u8>, RasterError> {
    if payload.is_empty() {
        return Err(RasterError::invalid("TIFF decode payload is empty"));
    }
    let mut limits = TiffLimits::default();
    limits.decoding_buffer_size = MAX_CODEC_BUFFER_BYTES;
    limits.intermediate_buffer_size = MAX_CODEC_BUFFER_BYTES;
    limits.ifd_value_size = 16 * 1024 * 1024;
    let mut decoder = TiffDecoder::new(Cursor::new(payload))
        .map_err(|error| RasterError::invalid(format!("TIFF decode failed: {error}")))?
        .with_limits(limits);

    let mut page_blobs: Vec<Vec<u8>> = Vec::new();
    let mut total_pixels: u64 = 0;
    loop {
        if page_blobs.len() >= MAX_TIFF_PAGES {
            return Err(RasterError::too_large("TIFF page count exceeds guardrails"));
        }
        let (width, height) = decoder
            .dimensions()
            .map_err(|error| RasterError::invalid(format!("TIFF dimensions failed: {error}")))?;
        if width == 0 || height == 0 {
            return Err(RasterError::invalid("TIFF dimensions must be non-zero"));
        }
        let frame_pixels = u64::from(width) * u64::from(height);
        total_pixels = total_pixels.saturating_add(frame_pixels);
        if width > MAX_CODEC_DIMENSION
            || height > MAX_CODEC_DIMENSION
            || frame_pixels > MAX_CODEC_PIXELS
            || total_pixels > MAX_CODEC_PIXELS * 4
        {
            return Err(RasterError::too_large(format!(
                "TIFF dimensions exceed guardrails: {width}x{height}"
            )));
        }
        let color_type = decoder
            .colortype()
            .map_err(|error| RasterError::invalid(format!("TIFF color type failed: {error}")))?;
        if !matches!(
            color_type,
            TiffColorType::Gray(1 | 2 | 4 | 8 | 16)
                | TiffColorType::GrayA(8 | 16)
                | TiffColorType::RGB(8 | 16)
                | TiffColorType::RGBA(8 | 16)
                | TiffColorType::Palette(1 | 2 | 4 | 8)
                | TiffColorType::CMYK(8)
        ) {
            return Err(RasterError::invalid(format!(
                "Unsupported TIFF color type: {color_type:?}"
            )));
        }
        let compression = tag_u16(&mut decoder, Tag::Compression).unwrap_or(0);
        let samples_per_pixel = tag_u16(&mut decoder, Tag::SamplesPerPixel).unwrap_or(0);
        let resolution_unit = tag_u16(&mut decoder, Tag::ResolutionUnit).unwrap_or(0);
        let predictor = tag_u16(&mut decoder, Tag::Predictor).unwrap_or(0);
        let rows_per_strip = tag_u32(&mut decoder, Tag::RowsPerStrip).unwrap_or(0);
        let x_res = tag_rational(&mut decoder, Tag::XResolution);
        let y_res = tag_rational(&mut decoder, Tag::YResolution);
        let strip_offsets = tag_u32_vec(&mut decoder, Tag::StripOffsets);
        let strip_byte_counts = tag_u32_vec(&mut decoder, Tag::StripByteCounts);
        let extra_samples = tag_u16_vec(&mut decoder, Tag::ExtraSamples);
        let color_map = if matches!(color_type, TiffColorType::Palette(_)) {
            Some(tag_u16_vec(&mut decoder, Tag::ColorMap))
        } else {
            None
        };

        // SAFETY(bounds): per-frame dimensions, pixel limit, aggregate pixel limit,
        // page count limit, supported color type, and `TiffLimits` are all enforced above.
        #[allow(clippy::disallowed_methods)]
        let decoded = decoder
            .read_image()
            .map_err(|error| RasterError::invalid(format!("TIFF pixel decode failed: {error}")))?;
        let rgba = tiff_result_to_rgba8(
            width as usize,
            height as usize,
            color_type,
            decoded,
            color_map.as_deref(),
        )?;

        let has_dpi = u8::from(x_res.is_some()) | (u8::from(y_res.is_some()) << 1);
        let (x_num, x_den) = x_res.unwrap_or((0, 1));
        let (y_num, y_den) = y_res.unwrap_or((0, 1));

        let mut page = Vec::with_capacity(
            56 + strip_offsets.len() * 4
                + strip_byte_counts.len() * 4
                + extra_samples.len() * 2
                + rgba.len(),
        );
        page.extend_from_slice(&width.to_le_bytes());
        page.extend_from_slice(&height.to_le_bytes());
        page.extend_from_slice(&compression.to_le_bytes());
        page.extend_from_slice(&samples_per_pixel.to_le_bytes());
        page.extend_from_slice(&resolution_unit.to_le_bytes());
        page.extend_from_slice(&predictor.to_le_bytes());
        page.extend_from_slice(&rows_per_strip.to_le_bytes());
        page.push(has_dpi);
        page.extend_from_slice(&[0u8; 3]);
        page.extend_from_slice(&x_num.to_le_bytes());
        page.extend_from_slice(&x_den.to_le_bytes());
        page.extend_from_slice(&y_num.to_le_bytes());
        page.extend_from_slice(&y_den.to_le_bytes());
        page.extend_from_slice(&(strip_offsets.len() as u32).to_le_bytes());
        for value in strip_offsets {
            page.extend_from_slice(&value.to_le_bytes());
        }
        page.extend_from_slice(&(strip_byte_counts.len() as u32).to_le_bytes());
        for value in strip_byte_counts {
            page.extend_from_slice(&value.to_le_bytes());
        }
        page.extend_from_slice(&(extra_samples.len() as u32).to_le_bytes());
        for value in extra_samples {
            page.extend_from_slice(&value.to_le_bytes());
        }
        let rgba_len = u32::try_from(rgba.len())
            .map_err(|_| RasterError::too_large("TIFF RGBA payload exceeds u32"))?;
        page.extend_from_slice(&rgba_len.to_le_bytes());
        page.extend_from_slice(&rgba);
        page_blobs.push(page);

        if !decoder.more_images() {
            break;
        }
        decoder
            .next_image()
            .map_err(|error| RasterError::invalid(format!("TIFF next image failed: {error}")))?;
    }

    let total_len: usize = 4 + page_blobs.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&(page_blobs.len() as u32).to_le_bytes());
    for page in page_blobs {
        out.extend_from_slice(&page);
    }
    Ok(out)
}

fn write_tiff_resolution<W: std::io::Write + std::io::Seek, C: tiff_colortype::ColorType>(
    image: &mut tiff::encoder::ImageEncoder<'_, W, C, tiff::encoder::TiffKindStandard>,
    x_num: u32,
    x_den: u32,
    y_num: u32,
    y_den: u32,
    unit: u16,
) -> Result<(), RasterError> {
    if unit == 0 {
        return Ok(());
    }
    let resolution_unit = match unit {
        1 => ResolutionUnit::None,
        2 => ResolutionUnit::Inch,
        3 => ResolutionUnit::Centimeter,
        _ => {
            return Err(RasterError::invalid(format!(
                "Unsupported TIFF resolution unit: {unit}"
            )));
        }
    };
    image
        .encoder()
        .write_tag(Tag::ResolutionUnit, resolution_unit.to_u16())
        .map_err(|error| RasterError::invalid(format!("TIFF resolution unit failed: {error}")))?;
    if x_den > 0 {
        image
            .encoder()
            .write_tag(Tag::XResolution, Rational { n: x_num, d: x_den })
            .map_err(|error| RasterError::invalid(format!("TIFF XResolution failed: {error}")))?;
    }
    if y_den > 0 {
        image
            .encoder()
            .write_tag(Tag::YResolution, Rational { n: y_num, d: y_den })
            .map_err(|error| RasterError::invalid(format!("TIFF YResolution failed: {error}")))?;
    }
    Ok(())
}

/// Encodes a single-page uncompressed little-endian Classic TIFF (Gray8, RGB8,
/// or straight-alpha RGBA8) with optional resolution tags.
pub(crate) fn encode_tiff_op(
    width: u32,
    height: u32,
    payload: &[u8],
) -> Result<Vec<u8>, RasterError> {
    if width == 0 || height == 0 {
        return Err(RasterError::invalid("TIFF dimensions must be non-zero"));
    }
    if width > MAX_CODEC_DIMENSION
        || height > MAX_CODEC_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_CODEC_PIXELS
    {
        return Err(RasterError::too_large(format!(
            "TIFF dimensions exceed guardrails: {width}x{height}"
        )));
    }
    if payload.len() < ENCODE_TIFF_HEADER_BYTES {
        return Err(RasterError::invalid("TIFF encode header is truncated"));
    }
    let x_num = read_u32_le(payload, 0, "TIFF encode header")?;
    let x_den = read_u32_le(payload, 4, "TIFF encode header")?;
    let y_num = read_u32_le(payload, 8, "TIFF encode header")?;
    let y_den = read_u32_le(payload, 12, "TIFF encode header")?;
    let unit = read_u16_le(payload, 16, "TIFF encode header")?;
    let channels = payload[18];
    let pixels = &payload[ENCODE_TIFF_HEADER_BYTES..];

    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(usize::try_from(height).ok()?))
        .and_then(|p| p.checked_mul(usize::from(channels)))
        .ok_or_else(|| RasterError::too_large("TIFF pixel payload overflow"))?;
    if pixels.len() != expected_len {
        return Err(RasterError::invalid(format!(
            "TIFF pixel payload length {} does not match {width}x{height}x{channels} ({expected_len})",
            pixels.len()
        )));
    }

    let mut output = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut output))
            .map_err(|error| RasterError::invalid(format!("TIFF encoder init failed: {error}")))?;
        match channels {
            1 => {
                let mut image = encoder
                    .new_image::<tiff_colortype::Gray8>(width, height)
                    .map_err(|error| {
                        RasterError::invalid(format!("TIFF image init failed: {error}"))
                    })?;
                write_tiff_resolution(&mut image, x_num, x_den, y_num, y_den, unit)?;
                image.write_data(pixels).map_err(|error| {
                    RasterError::invalid(format!("TIFF image write failed: {error}"))
                })?;
            }
            3 => {
                let mut image = encoder
                    .new_image::<tiff_colortype::RGB8>(width, height)
                    .map_err(|error| {
                        RasterError::invalid(format!("TIFF image init failed: {error}"))
                    })?;
                write_tiff_resolution(&mut image, x_num, x_den, y_num, y_den, unit)?;
                image.write_data(pixels).map_err(|error| {
                    RasterError::invalid(format!("TIFF image write failed: {error}"))
                })?;
            }
            4 => {
                let mut image = encoder
                    .new_image::<tiff_colortype::RGB8>(width, height)
                    .map_err(|error| {
                        RasterError::invalid(format!("TIFF image init failed: {error}"))
                    })?;
                image
                    .extra_samples(&[ExtraSamples::UnassociatedAlpha])
                    .map_err(|error| {
                        RasterError::invalid(format!("TIFF extra samples failed: {error}"))
                    })?;
                write_tiff_resolution(&mut image, x_num, x_den, y_num, y_den, unit)?;
                image.write_data(pixels).map_err(|error| {
                    RasterError::invalid(format!("TIFF image write failed: {error}"))
                })?;
            }
            _ => {
                return Err(RasterError::invalid(format!(
                    "Unsupported TIFF channel count: {channels}"
                )));
            }
        }
    }
    Ok(output)
}
