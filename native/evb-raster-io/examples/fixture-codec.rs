use std::env;
use std::io::{self, Cursor, Read, Write};
use std::process::ExitCode;

use crc32fast::Hasher;
use png::{
    text_metadata::TEXtChunk, BitDepth, ColorType as PngColorType, Compression, Decoder, Encoder,
    Filter, Limits as PngLimits, PixelDimensions, Transformations, Unit,
};
use tiff::{
    decoder::{
        ifd::Value as TiffValue, Decoder as TiffDecoder, DecodingResult, Limits as TiffLimits,
    },
    encoder::{colortype as tiff_colortype, Rational, TiffEncoder},
    tags::{ExtraSamples, ResolutionUnit, Tag},
    ColorType as TiffColorType,
};

const MAX_CODEC_DIMENSION: u32 = 65_535;
const MAX_CODEC_PIXELS: u64 = 100_000_000;
const MAX_CODEC_BUFFER_BYTES: usize = 256 * 1024 * 1024;
const MAX_STDIN_BYTES: u64 = (MAX_CODEC_BUFFER_BYTES + 1024 * 1024) as u64;
const MAX_TIFF_PAGES: usize = 4_096;

const PNG_FLAG_HAS_RESOLUTION: u8 = 1 << 0;
const PNG_FLAG_HAS_PALETTE: u8 = 1 << 1;
const PNG_FLAG_PALETTE_HAS_ALPHA: u8 = 1 << 2;
const PNG_ENCODE_FLAG_FAST: u8 = 1 << 1;

const ENCODE_PNG_HEADER_BYTES: usize = 28;
const ENCODE_TIFF_HEADER_BYTES: usize = 27;

fn read_u16_le(bytes: &[u8], offset: usize, label: &str) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("{label} is truncated"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize, label: &str) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("{label} is truncated"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn png_color_type_from_u8(value: u8) -> Result<PngColorType, String> {
    match value {
        0 => Ok(PngColorType::Grayscale),
        2 => Ok(PngColorType::Rgb),
        3 => Ok(PngColorType::Indexed),
        4 => Ok(PngColorType::GrayscaleAlpha),
        6 => Ok(PngColorType::Rgba),
        _ => Err(format!("Unsupported PNG color type: {value}")),
    }
}

fn png_channels(color_type: PngColorType) -> u8 {
    match color_type {
        PngColorType::Grayscale | PngColorType::Indexed => 1,
        PngColorType::GrayscaleAlpha => 2,
        PngColorType::Rgb => 3,
        PngColorType::Rgba => 4,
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

fn png_bit_depth_from_u8(value: u8) -> Result<BitDepth, String> {
    match value {
        1 => Ok(BitDepth::One),
        2 => Ok(BitDepth::Two),
        4 => Ok(BitDepth::Four),
        8 => Ok(BitDepth::Eight),
        16 => Ok(BitDepth::Sixteen),
        _ => Err(format!("Unsupported PNG bit depth: {value}")),
    }
}

fn verify_all_png_chunk_crcs(bytes: &[u8]) -> Result<(), String> {
    if bytes.get(..8) != Some(b"\x89PNG\r\n\x1a\n") {
        return Err("Invalid PNG signature".to_string());
    }
    let mut offset = 8usize;
    while offset < bytes.len() {
        let len_bytes = bytes
            .get(offset..offset + 4)
            .ok_or_else(|| "Truncated PNG chunk header".to_string())?;
        let length =
            u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let data_end = offset
            .checked_add(8)
            .and_then(|v| v.checked_add(length))
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or_else(|| "PNG chunk CRC overflow".to_string())?;
        if crc_end > bytes.len() {
            return Err("Truncated PNG chunk payload".to_string());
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
            return Err(format!("PNG chunk CRC mismatch at offset {offset}"));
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
fn decode_png_op(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.is_empty() {
        return Err("PNG decode payload is empty".to_string());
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
        .map_err(|error| format!("PNG decode failed: {error}"))?;

    let info = reader.info();
    let width = info.width;
    let height = info.height;
    if width == 0 || height == 0 {
        return Err("PNG dimensions must be non-zero".to_string());
    }
    if width > MAX_CODEC_DIMENSION
        || height > MAX_CODEC_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_CODEC_PIXELS
    {
        return Err(format!(
            "PNG dimensions exceed guardrails: {width}x{height}"
        ));
    }
    let depth = png_bit_depth_to_u8(info.bit_depth);
    let color_type = info.color_type;
    let channels = png_channels(color_type);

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
        if matches!(color_type, PngColorType::Indexed) {
            let plte = info
                .palette
                .as_deref()
                .ok_or_else(|| "Indexed PNG is missing a PLTE chunk".to_string())?;
            if plte.len() % 3 != 0 {
                return Err("Indexed PNG PLTE chunk length is not a multiple of 3".to_string());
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
            let count_u16 =
                u16::try_from(count).map_err(|_| "PNG palette entry count overflow".to_string())?;
            (count_u16, has_alpha, bytes)
        } else {
            (0u16, false, Vec::new())
        };

    let output_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG decoded image size overflow".to_string())?;
    if output_size > MAX_CODEC_BUFFER_BYTES {
        return Err("PNG decoded buffer exceeds admission ceiling".to_string());
    }
    let mut pixel_bytes = vec![0u8; output_size];
    let frame = reader
        .next_frame(&mut pixel_bytes)
        .map_err(|error| format!("PNG decode failed: {error}"))?;
    pixel_bytes.truncate(frame.buffer_size());
    reader
        .finish()
        .map_err(|error| format!("PNG trailing chunks failed: {error}"))?;

    let text_entries: Vec<(&[u8], &[u8])> = reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .map(|chunk| (chunk.keyword.as_bytes(), chunk.text.as_bytes()))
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
    if matches!(color_type, PngColorType::Indexed) {
        flags |= PNG_FLAG_HAS_PALETTE;
    }
    if palette_has_alpha {
        flags |= PNG_FLAG_PALETTE_HAS_ALPHA;
    }

    let data_byte_len = u32::try_from(pixel_bytes.len())
        .map_err(|_| "PNG pixel payload exceeds u32".to_string())?;
    let text_count = u32::try_from(text_entries.len())
        .map_err(|_| "PNG text chunk count exceeds u32".to_string())?;
    let text_bytes_len: usize = text_entries
        .iter()
        .map(|(k, v)| 8 + k.len() + v.len())
        .sum();

    let mut out = Vec::with_capacity(30 + palette_bytes.len() + pixel_bytes.len() + text_bytes_len);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(depth);
    out.push(channels);
    out.push(flags);
    out.push(res_unit);
    out.extend_from_slice(&res_x.to_le_bytes());
    out.extend_from_slice(&res_y.to_le_bytes());
    out.extend_from_slice(&palette_entries.to_le_bytes());
    out.extend_from_slice(&data_byte_len.to_le_bytes());
    out.extend_from_slice(&text_count.to_le_bytes());
    out.extend_from_slice(&palette_bytes);
    out.extend_from_slice(&pixel_bytes);
    for (key, val) in text_entries {
        let key_len =
            u32::try_from(key.len()).map_err(|_| "PNG text keyword exceeds u32".to_string())?;
        let val_len =
            u32::try_from(val.len()).map_err(|_| "PNG text value exceeds u32".to_string())?;
        out.extend_from_slice(&key_len.to_le_bytes());
        out.extend_from_slice(key);
        out.extend_from_slice(&val_len.to_le_bytes());
        out.extend_from_slice(val);
    }
    Ok(out)
}

/// Encodes a PNG across bit depths (1/2/4/8/16), color types (Gray, RGB,
/// Indexed + optional tRNS, GrayAlpha, RGBA), optional pHYs resolution, and
/// optional tEXt chunks (written after IDAT).
fn encode_png_op(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() < ENCODE_PNG_HEADER_BYTES {
        return Err("PNG encode header is truncated".to_string());
    }
    let width = read_u32_le(payload, 0, "PNG encode header")?;
    let height = read_u32_le(payload, 4, "PNG encode header")?;
    if width == 0 || height == 0 {
        return Err("PNG dimensions must be non-zero".to_string());
    }
    if width > MAX_CODEC_DIMENSION
        || height > MAX_CODEC_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_CODEC_PIXELS
    {
        return Err(format!(
            "PNG dimensions exceed guardrails: {width}x{height}"
        ));
    }
    let requested_depth = payload[8];
    let color_type = png_color_type_from_u8(payload[9])?;
    let bit_depth = png_bit_depth_from_u8(requested_depth)?;
    let flags = payload[10];
    let res_unit = payload[11];
    let has_resolution = (flags & PNG_FLAG_HAS_RESOLUTION) != 0;
    let fast_compression = (flags & PNG_ENCODE_FLAG_FAST) != 0;
    let palette_has_alpha = (flags & PNG_FLAG_PALETTE_HAS_ALPHA) != 0;
    let res_x = read_u32_le(payload, 12, "PNG encode header")?;
    let res_y = read_u32_le(payload, 16, "PNG encode header")?;
    let palette_entries = usize::from(read_u16_le(payload, 20, "PNG encode header")?);
    let text_count = usize::from(read_u16_le(payload, 22, "PNG encode header")?);
    let data_byte_len = read_u32_le(payload, 24, "PNG encode header")? as usize;

    let mut cursor = ENCODE_PNG_HEADER_BYTES;
    let palette_stride = if palette_has_alpha { 4 } else { 3 };
    let palette_bytes_len = palette_entries
        .checked_mul(palette_stride)
        .ok_or_else(|| "PNG palette length overflow".to_string())?;
    let palette_end = cursor
        .checked_add(palette_bytes_len)
        .ok_or_else(|| "PNG encode palette is truncated".to_string())?;
    let palette_slice = payload
        .get(cursor..palette_end)
        .ok_or_else(|| "PNG encode palette is truncated".to_string())?;
    cursor = palette_end;

    let pixel_end = cursor
        .checked_add(data_byte_len)
        .ok_or_else(|| "PNG encode pixel payload is truncated".to_string())?;
    let pixel_slice = payload
        .get(cursor..pixel_end)
        .ok_or_else(|| "PNG encode pixel payload is truncated".to_string())?;
    cursor = pixel_end;

    let mut text_chunks = Vec::with_capacity(text_count);
    for _ in 0..text_count {
        let key_len = read_u32_le(payload, cursor, "PNG text keyword length")? as usize;
        cursor += 4;
        let key_end = cursor
            .checked_add(key_len)
            .ok_or_else(|| "PNG text keyword is truncated".to_string())?;
        let key_bytes = payload
            .get(cursor..key_end)
            .ok_or_else(|| "PNG text keyword is truncated".to_string())?;
        cursor = key_end;
        let val_len = read_u32_le(payload, cursor, "PNG text value length")? as usize;
        cursor += 4;
        let val_end = cursor
            .checked_add(val_len)
            .ok_or_else(|| "PNG text value is truncated".to_string())?;
        let val_bytes = payload
            .get(cursor..val_end)
            .ok_or_else(|| "PNG text value is truncated".to_string())?;
        cursor = val_end;
        let key = String::from_utf8(key_bytes.to_vec())
            .map_err(|_| "PNG text keyword must be UTF-8".to_string())?;
        let val = String::from_utf8(val_bytes.to_vec())
            .map_err(|_| "PNG text value must be UTF-8".to_string())?;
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
        if matches!(color_type, PngColorType::Indexed) {
            if palette_entries == 0 {
                return Err("Indexed PNG encode requires a non-empty palette".to_string());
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
            .map_err(|error| format!("PNG encode header failed: {error}"))?;
        if requested_depth == 16 {
            if pixel_slice.len() % 2 != 0 {
                return Err("16-bit PNG pixel payload must have even byte length".to_string());
            }
            let mut be_pixels = pixel_slice.to_vec();
            for sample in be_pixels.chunks_exact_mut(2) {
                sample.swap(0, 1);
            }
            writer
                .write_image_data(&be_pixels)
                .map_err(|error| format!("PNG encode data failed: {error}"))?;
        } else {
            writer
                .write_image_data(pixel_slice)
                .map_err(|error| format!("PNG encode data failed: {error}"))?;
        }
        for (key, val) in text_chunks {
            writer
                .write_text_chunk(&TEXtChunk::new(key, val))
                .map_err(|error| format!("PNG text chunk failed: {error}"))?;
        }
        writer
            .finish()
            .map_err(|error| format!("PNG encode finish failed: {error}"))?;
    }
    Ok(output)
}

fn tag_u16<R: io::Read + io::Seek>(decoder: &mut TiffDecoder<R>, tag: Tag) -> Option<u16> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u32().ok())
        .and_then(|v| u16::try_from(v).ok())
}

fn tag_u32<R: io::Read + io::Seek>(decoder: &mut TiffDecoder<R>, tag: Tag) -> Option<u32> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u32().ok())
}

fn tag_u32_vec<R: io::Read + io::Seek>(decoder: &mut TiffDecoder<R>, tag: Tag) -> Vec<u32> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u32_vec().ok())
        .unwrap_or_default()
}

fn tag_u16_vec<R: io::Read + io::Seek>(decoder: &mut TiffDecoder<R>, tag: Tag) -> Vec<u16> {
    decoder
        .get_tag(tag)
        .ok()
        .and_then(|value| value.into_u16_vec().ok())
        .unwrap_or_default()
}

fn tag_rational<R: io::Read + io::Seek>(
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
) -> Result<Vec<u8>, String> {
    let bits_usize = usize::from(bits);
    let mask = (1u16 << bits_usize) - 1;
    let row_bytes = (width * bits_usize).div_ceil(8);
    if src.len() < row_bytes * height {
        return Err("TIFF sub-byte pixel buffer is truncated".to_string());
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
) -> Result<Vec<u8>, String> {
    let pixels = width
        .checked_mul(height)
        .ok_or_else(|| "TIFF pixel count overflow".to_string())?;
    let mut rgba = vec![0u8; pixels * 4];
    match (color_type, result) {
        (TiffColorType::RGBA(8), DecodingResult::U8(data)) => {
            if data.len() < pixels * 4 {
                return Err("TIFF RGBA8 buffer is truncated".to_string());
            }
            rgba.copy_from_slice(&data[..pixels * 4]);
        }
        (TiffColorType::RGBA(16), DecodingResult::U16(data)) => {
            if data.len() < pixels * 4 {
                return Err("TIFF RGBA16 buffer is truncated".to_string());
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
                return Err("TIFF RGB8 buffer is truncated".to_string());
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
                return Err("TIFF RGB16 buffer is truncated".to_string());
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
                return Err("TIFF Gray8 buffer is truncated".to_string());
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
                return Err("TIFF Gray16 buffer is truncated".to_string());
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
                return Err("TIFF GrayA8 buffer is truncated".to_string());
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
                return Err("TIFF GrayA16 buffer is truncated".to_string());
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
            let map =
                color_map.ok_or_else(|| "Palette TIFF is missing ColorMap tag".to_string())?;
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
                return Err("TIFF CMYK8 buffer is truncated".to_string());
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
            return Err(format!("Unsupported TIFF color type: {other:?}"));
        }
    }
    Ok(rgba)
}

/// Decodes all IFDs of a classic or BigTIFF file into tag metadata and RGBA8 pixels.
fn decode_tiff_op(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.is_empty() {
        return Err("TIFF decode payload is empty".to_string());
    }
    let mut limits = TiffLimits::default();
    limits.decoding_buffer_size = MAX_CODEC_BUFFER_BYTES;
    limits.intermediate_buffer_size = MAX_CODEC_BUFFER_BYTES;
    limits.ifd_value_size = 16 * 1024 * 1024;
    let mut decoder = TiffDecoder::new(Cursor::new(payload))
        .map_err(|error| format!("TIFF decode failed: {error}"))?
        .with_limits(limits);

    let mut page_blobs: Vec<Vec<u8>> = Vec::new();
    let mut total_pixels: u64 = 0;
    loop {
        if page_blobs.len() >= MAX_TIFF_PAGES {
            return Err("TIFF page count exceeds guardrails".to_string());
        }
        let (width, height) = decoder
            .dimensions()
            .map_err(|error| format!("TIFF dimensions failed: {error}"))?;
        if width == 0 || height == 0 {
            return Err("TIFF dimensions must be non-zero".to_string());
        }
        let frame_pixels = u64::from(width) * u64::from(height);
        total_pixels = total_pixels.saturating_add(frame_pixels);
        if width > MAX_CODEC_DIMENSION
            || height > MAX_CODEC_DIMENSION
            || frame_pixels > MAX_CODEC_PIXELS
            || total_pixels > MAX_CODEC_PIXELS * 4
        {
            return Err(format!(
                "TIFF dimensions exceed guardrails: {width}x{height}"
            ));
        }
        let color_type = decoder
            .colortype()
            .map_err(|error| format!("TIFF color type failed: {error}"))?;
        // tiff 0.11 identifies BlackIsZero gray with straight alpha as multiband.
        let color_type = if matches!(
            color_type,
            TiffColorType::Multiband {
                bit_depth: 8,
                num_samples: 2
            }
        ) && tag_u16(&mut decoder, Tag::PhotometricInterpretation) == Some(1)
            && tag_u16_vec(&mut decoder, Tag::ExtraSamples) == [2]
            && tag_u16_vec(&mut decoder, Tag::BitsPerSample) == [8, 8]
            && tag_u16_vec(&mut decoder, Tag::SampleFormat)
                .iter()
                .all(|&f| f == 1)
        {
            TiffColorType::GrayA(8)
        } else {
            color_type
        };
        if !matches!(
            color_type,
            TiffColorType::Gray(1 | 2 | 4 | 8 | 16)
                | TiffColorType::GrayA(8 | 16)
                | TiffColorType::RGB(8 | 16)
                | TiffColorType::RGBA(8 | 16)
                | TiffColorType::Palette(1 | 2 | 4 | 8)
                | TiffColorType::CMYK(8)
        ) {
            return Err(format!("Unsupported TIFF color type: {color_type:?}"));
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
            .map_err(|error| format!("TIFF pixel decode failed: {error}"))?;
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
            53 + strip_offsets.len() * 4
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
        let rgba_len =
            u32::try_from(rgba.len()).map_err(|_| "TIFF RGBA payload exceeds u32".to_string())?;
        page.extend_from_slice(&rgba_len.to_le_bytes());
        page.extend_from_slice(&rgba);
        page_blobs.push(page);

        if !decoder.more_images() {
            break;
        }
        decoder
            .next_image()
            .map_err(|error| format!("TIFF next image failed: {error}"))?;
    }

    let total_len: usize = 4 + page_blobs.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&(page_blobs.len() as u32).to_le_bytes());
    for page in page_blobs {
        out.extend_from_slice(&page);
    }
    Ok(out)
}

fn write_tiff_resolution<W: io::Write + io::Seek, C: tiff_colortype::ColorType>(
    image: &mut tiff::encoder::ImageEncoder<'_, W, C, tiff::encoder::TiffKindStandard>,
    x_num: u32,
    x_den: u32,
    y_num: u32,
    y_den: u32,
    unit: u16,
) -> Result<(), String> {
    if unit == 0 {
        return Ok(());
    }
    let resolution_unit = match unit {
        1 => ResolutionUnit::None,
        2 => ResolutionUnit::Inch,
        3 => ResolutionUnit::Centimeter,
        _ => return Err(format!("Unsupported TIFF resolution unit: {unit}")),
    };
    image
        .encoder()
        .write_tag(Tag::ResolutionUnit, resolution_unit.to_u16())
        .map_err(|error| format!("TIFF resolution unit failed: {error}"))?;
    if x_den > 0 {
        image
            .encoder()
            .write_tag(Tag::XResolution, Rational { n: x_num, d: x_den })
            .map_err(|error| format!("TIFF XResolution failed: {error}"))?;
    }
    if y_den > 0 {
        image
            .encoder()
            .write_tag(Tag::YResolution, Rational { n: y_num, d: y_den })
            .map_err(|error| format!("TIFF YResolution failed: {error}"))?;
    }
    Ok(())
}

/// Encodes a single-page uncompressed little-endian Classic TIFF (Gray8, RGB8,
/// or straight-alpha RGBA8) with optional resolution tags.
fn encode_tiff_op(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() < ENCODE_TIFF_HEADER_BYTES {
        return Err("TIFF encode header is truncated".to_string());
    }
    let width = read_u32_le(payload, 0, "TIFF encode header")?;
    let height = read_u32_le(payload, 4, "TIFF encode header")?;
    if width == 0 || height == 0 {
        return Err("TIFF dimensions must be non-zero".to_string());
    }
    if width > MAX_CODEC_DIMENSION
        || height > MAX_CODEC_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_CODEC_PIXELS
    {
        return Err(format!(
            "TIFF dimensions exceed guardrails: {width}x{height}"
        ));
    }
    let x_num = read_u32_le(payload, 8, "TIFF encode header")?;
    let x_den = read_u32_le(payload, 12, "TIFF encode header")?;
    let y_num = read_u32_le(payload, 16, "TIFF encode header")?;
    let y_den = read_u32_le(payload, 20, "TIFF encode header")?;
    let unit = read_u16_le(payload, 24, "TIFF encode header")?;
    let channels = payload[26];
    let pixels = &payload[ENCODE_TIFF_HEADER_BYTES..];

    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(usize::try_from(height).ok()?))
        .and_then(|p| p.checked_mul(usize::from(channels)))
        .ok_or_else(|| "TIFF pixel payload overflow".to_string())?;
    if pixels.len() != expected_len {
        return Err(format!(
            "TIFF pixel payload length {} does not match {width}x{height}x{channels} ({expected_len})",
            pixels.len()
        ));
    }

    let mut output = Vec::new();
    {
        let mut encoder = TiffEncoder::new(Cursor::new(&mut output))
            .map_err(|error| format!("TIFF encoder init failed: {error}"))?;
        match channels {
            1 => {
                let mut image = encoder
                    .new_image::<tiff_colortype::Gray8>(width, height)
                    .map_err(|error| format!("TIFF image init failed: {error}"))?;
                write_tiff_resolution(&mut image, x_num, x_den, y_num, y_den, unit)?;
                image
                    .write_data(pixels)
                    .map_err(|error| format!("TIFF image write failed: {error}"))?;
            }
            3 => {
                let mut image = encoder
                    .new_image::<tiff_colortype::RGB8>(width, height)
                    .map_err(|error| format!("TIFF image init failed: {error}"))?;
                write_tiff_resolution(&mut image, x_num, x_den, y_num, y_den, unit)?;
                image
                    .write_data(pixels)
                    .map_err(|error| format!("TIFF image write failed: {error}"))?;
            }
            4 => {
                let mut image = encoder
                    .new_image::<tiff_colortype::RGB8>(width, height)
                    .map_err(|error| format!("TIFF image init failed: {error}"))?;
                image
                    .extra_samples(&[ExtraSamples::UnassociatedAlpha])
                    .map_err(|error| format!("TIFF extra samples failed: {error}"))?;
                write_tiff_resolution(&mut image, x_num, x_den, y_num, y_den, unit)?;
                image
                    .write_data(pixels)
                    .map_err(|error| format!("TIFF image write failed: {error}"))?;
            }
            _ => {
                return Err(format!("Unsupported TIFF channel count: {channels}"));
            }
        }
    }
    Ok(output)
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let op = args.next().ok_or_else(|| {
        "Usage: fixture-codec <decode-png|encode-png|decode-tiff|encode-tiff>".to_string()
    })?;
    if args.next().is_some() {
        return Err(
            "Usage: fixture-codec <decode-png|encode-png|decode-tiff|encode-tiff>".to_string(),
        );
    }

    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_STDIN_BYTES + 1)
        .read_to_end(&mut input)
        .map_err(|error| format!("Failed to read fixture-codec stdin: {error}"))?;
    if input.len() as u64 > MAX_STDIN_BYTES {
        return Err("Fixture codec input exceeds admission ceiling".to_string());
    }

    let output = match op.as_str() {
        "decode-png" => decode_png_op(&input)?,
        "encode-png" => encode_png_op(&input)?,
        "decode-tiff" => decode_tiff_op(&input)?,
        "encode-tiff" => encode_tiff_op(&input)?,
        other => return Err(format!("Unsupported fixture-codec operation: {other}")),
    };

    let mut stdout = io::stdout().lock();
    stdout
        .write_all(&output)
        .map_err(|error| format!("Failed to write fixture-codec stdout: {error}"))?;
    stdout
        .flush()
        .map_err(|error| format!("Failed to flush fixture-codec stdout: {error}"))?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
