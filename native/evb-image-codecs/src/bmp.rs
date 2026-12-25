//! Pure-Rust BMP decoder with upfront pixel-limit validation and white
//! compositing for alpha-bearing 32-bit bitmaps.

use crate::{
    assert_pixel_limit, composite_4bpp_row_over_white, composite_channel_over_white, DecodedRaster,
    Result,
};

const BMP_FILE_HEADER_LEN: usize = 14;
const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const BITMAPV5_HEADER_LEN: usize = 124;
const PROFILE_EMBEDDED: u32 = 0x4D42_4544; // 'MBED'
const MAX_BMP_ICC_PROFILE_BYTES: usize = 16 * 1024 * 1024;
const METERS_PER_INCH: f64 = 0.0254;

struct BmpHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bits_per_pixel: u16,
    compression: u32,
    pixel_offset: usize,
    dib_size: usize,
    external_mask_bytes: usize,
    palette_entry_size: usize,
    palette_count: usize,
    dpi: Option<(u32, u32)>,
    masks: [u32; 4],
    has_explicit_masks: bool,
    icc_profile_range: Option<(usize, usize)>,
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or("Truncated BMP header")?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or("Truncated BMP header")?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Result<i32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or("Truncated BMP header")?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_bmp_header(bytes: &[u8]) -> Result<BmpHeader> {
    if bytes.len() < BMP_FILE_HEADER_LEN + 12 || &bytes[0..2] != b"BM" {
        return Err("Invalid BMP signature".into());
    }
    let pixel_offset = read_u32_le(bytes, 10)? as usize;
    let dib_size = read_u32_le(bytes, BMP_FILE_HEADER_LEN)? as usize;
    if dib_size < 12 || BMP_FILE_HEADER_LEN.saturating_add(dib_size) > bytes.len() {
        return Err("Invalid BMP DIB header size".into());
    }

    if dib_size == 12 {
        // BITMAPCOREHEADER (OS/2 1.x)
        let width = u32::from(read_u16_le(bytes, 18)?);
        let height = u32::from(read_u16_le(bytes, 20)?);
        let planes = read_u16_le(bytes, 22)?;
        let bits_per_pixel = read_u16_le(bytes, 24)?;
        if planes != 1 {
            return Err(format!("Unsupported BMP plane count: {planes}").into());
        }
        let palette_count = if bits_per_pixel <= 8 {
            1usize << bits_per_pixel
        } else {
            0
        };
        return Ok(BmpHeader {
            width,
            height,
            top_down: false,
            bits_per_pixel,
            compression: BI_RGB,
            pixel_offset,
            dib_size,
            external_mask_bytes: 0,
            palette_entry_size: 3,
            palette_count,
            dpi: None,
            masks: [0; 4],
            has_explicit_masks: false,
            icc_profile_range: None,
        });
    }

    if dib_size < 40 {
        return Err(format!("Unsupported BMP DIB header size: {dib_size}").into());
    }

    let raw_width = read_i32_le(bytes, 18)?;
    let raw_height = read_i32_le(bytes, 22)?;
    if raw_width <= 0 || raw_height == 0 || raw_height == i32::MIN {
        return Err("Invalid BMP dimensions".into());
    }
    let width = raw_width as u32;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    let planes = read_u16_le(bytes, 26)?;
    if planes != 1 {
        return Err(format!("Unsupported BMP plane count: {planes}").into());
    }
    let bits_per_pixel = read_u16_le(bytes, 28)?;
    let compression = read_u32_le(bytes, 30)?;
    let x_ppm = read_i32_le(bytes, 38)?;
    let y_ppm = read_i32_le(bytes, 42)?;
    let colors_used = read_u32_le(bytes, 46)? as usize;

    let dpi = if x_ppm > 0 && y_ppm > 0 {
        let dpi_x = (f64::from(x_ppm) * METERS_PER_INCH).round() as u32;
        let dpi_y = (f64::from(y_ppm) * METERS_PER_INCH).round() as u32;
        if dpi_x > 0 && dpi_y > 0 {
            Some((dpi_x, dpi_y))
        } else {
            None
        }
    } else {
        None
    };

    let mut masks = [0u32; 4];
    let mut has_explicit_masks = false;
    let mut external_mask_bytes = 0usize;
    if dib_size >= 52 {
        masks[0] = read_u32_le(bytes, 54)?;
        masks[1] = read_u32_le(bytes, 58)?;
        masks[2] = read_u32_le(bytes, 62)?;
        if dib_size >= 56 {
            masks[3] = read_u32_le(bytes, 66)?;
        }
        has_explicit_masks =
            compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS || dib_size >= 56;
    } else if compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS {
        let mask_offset = BMP_FILE_HEADER_LEN + dib_size;
        masks[0] = read_u32_le(bytes, mask_offset)?;
        masks[1] = read_u32_le(bytes, mask_offset + 4)?;
        masks[2] = read_u32_le(bytes, mask_offset + 8)?;
        if compression == BI_ALPHABITFIELDS {
            masks[3] = read_u32_le(bytes, mask_offset + 12)?;
            external_mask_bytes = 16;
        } else {
            external_mask_bytes = 12;
        }
        has_explicit_masks = true;
    }

    let palette_count = if colors_used > 0 {
        colors_used
    } else if bits_per_pixel <= 8 {
        1usize << bits_per_pixel
    } else {
        0
    };

    let icc_profile_range = if dib_size >= BITMAPV5_HEADER_LEN {
        let cs_type = read_u32_le(bytes, BMP_FILE_HEADER_LEN + 56)?;
        if cs_type == PROFILE_EMBEDDED {
            let profile_offset = read_u32_le(bytes, BMP_FILE_HEADER_LEN + 112)? as usize;
            let profile_size = read_u32_le(bytes, BMP_FILE_HEADER_LEN + 116)? as usize;
            if (128..=MAX_BMP_ICC_PROFILE_BYTES).contains(&profile_size) {
                BMP_FILE_HEADER_LEN
                    .checked_add(profile_offset)
                    .and_then(|start| start.checked_add(profile_size).map(|end| (start, end)))
                    .filter(|&(start, end)| end <= bytes.len() && start < end)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    Ok(BmpHeader {
        width,
        height,
        top_down,
        bits_per_pixel,
        compression,
        pixel_offset,
        dib_size,
        external_mask_bytes,
        palette_entry_size: 4,
        palette_count,
        dpi,
        masks,
        has_explicit_masks,
        icc_profile_range,
    })
}

/// Reads BMP dimensions without decoding pixel data.
pub fn read_bmp_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    let header = parse_bmp_header(bytes)?;
    Ok((header.width, header.height))
}

const fn build_channel_lut<const N: usize>() -> [u8; N] {
    let mut table = [0u8; N];
    let max_val = (N - 1) as u64;
    let mut i = 0;
    while i < N {
        table[i] = ((i as u64 * 255 + max_val / 2) / max_val) as u8;
        i += 1;
    }
    table
}

const LUT5: [u8; 32] = build_channel_lut::<32>();
const LUT6: [u8; 64] = build_channel_lut::<64>();

#[derive(Clone, Copy)]
struct ChannelMask {
    mask: u32,
    shift: u32,
    max_val: u32,
}

impl ChannelMask {
    #[inline]
    const fn new(mask: u32) -> Self {
        if mask == 0 {
            Self {
                mask: 0,
                shift: 0,
                max_val: 0,
            }
        } else {
            let shift = mask.trailing_zeros();
            Self {
                mask,
                shift,
                max_val: mask >> shift,
            }
        }
    }

    #[inline(always)]
    fn extract(self, word: u32) -> u8 {
        if self.max_val == 0 {
            return 0;
        }
        let value = (word & self.mask) >> self.shift;
        match self.max_val {
            255 => value as u8,
            31 => LUT5[value as usize],
            63 => LUT6[value as usize],
            max_val => {
                ((u64::from(value) * 255 + u64::from(max_val) / 2) / u64::from(max_val)) as u8
            }
        }
    }

    /// Returns the little-endian byte offset `0..=3` when this mask selects an
    /// exact 8-bit lane (`0xFF << (8 * lane)`).
    #[inline]
    const fn byte_lane(self) -> Option<usize> {
        if self.max_val == 255 && self.shift.is_multiple_of(8) && self.shift <= 24 {
            Some((self.shift / 8) as usize)
        } else {
            None
        }
    }
}

/// Whether any 32-bit pixel uses the alpha its header declares. Many programs declare it and leave
/// every value at 0: such a picture is opaque, not invisible.
fn uses_alpha(pixels: &[u8], alpha_mask: u32) -> bool {
    pixels
        .chunks_exact(4)
        .any(|px| u32::from_le_bytes([px[0], px[1], px[2], px[3]]) & alpha_mask != 0)
}

/// Decodes a BMP image into opaque interleaved RGB8 pixels.
pub fn decode_bmp(bytes: &[u8], max_pixels: u64) -> Result<DecodedRaster> {
    let header = parse_bmp_header(bytes)?;
    assert_pixel_limit(header.width, header.height, max_pixels)?;
    let required_palette_entries = if header.bits_per_pixel <= 8 {
        header.palette_count.min(256)
    } else {
        0
    };
    let min_pixel_offset = BMP_FILE_HEADER_LEN
        .checked_add(header.dib_size)
        .and_then(|offset| offset.checked_add(header.external_mask_bytes))
        .and_then(|offset| {
            required_palette_entries
                .checked_mul(header.palette_entry_size)
                .and_then(|palette_bytes| offset.checked_add(palette_bytes))
        })
        .ok_or("BMP metadata offset overflow")?;
    if header.pixel_offset < min_pixel_offset || header.pixel_offset > bytes.len() {
        return Err("BMP pixel data offset is out of bounds".into());
    }

    let width = header.width as usize;
    let height = header.height as usize;
    let out_len = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(3))
        .ok_or("BMP output buffer size overflow")?;
    let mut rgb = vec![255u8; out_len];

    let pixel_data = &bytes[header.pixel_offset..];
    let row_index = |row: usize| -> usize {
        if header.top_down {
            row
        } else {
            height - 1 - row
        }
    };

    match header.compression {
        BI_RGB => match header.bits_per_pixel {
            1 | 4 | 8 => {
                let palette = read_palette(bytes, &header)?;
                let bpp = usize::from(header.bits_per_pixel);
                let row_stride = width
                    .checked_mul(bpp)
                    .ok_or("BMP indexed row size overflow")?
                    .div_ceil(8)
                    .div_ceil(4)
                    .checked_mul(4)
                    .ok_or("BMP indexed row stride overflow")?;
                let required = row_stride
                    .checked_mul(height)
                    .ok_or("BMP pixel data size overflow")?;
                if pixel_data.len() < required {
                    return Err("Truncated BMP indexed pixel data".into());
                }
                for src_y in 0..height {
                    let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                    let dst_y = row_index(src_y);
                    let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                    for (x, dst_px) in dst_row.chunks_exact_mut(3).enumerate() {
                        let idx = match bpp {
                            1 => ((src_row[x >> 3] >> (7 - (x & 7))) & 1) as usize,
                            4 => {
                                let b = src_row[x >> 1];
                                (if x & 1 == 0 { b >> 4 } else { b & 0x0f }) as usize
                            }
                            8 => usize::from(src_row[x]),
                            _ => unreachable!(),
                        };
                        let color = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                        dst_px.copy_from_slice(&color);
                    }
                }
            }
            16 => {
                let row_stride = width
                    .checked_mul(2)
                    .ok_or("BMP 16-bit row size overflow")?
                    .div_ceil(4)
                    .checked_mul(4)
                    .ok_or("BMP 16-bit row stride overflow")?;
                let required = row_stride
                    .checked_mul(height)
                    .ok_or("BMP pixel data size overflow")?;
                if pixel_data.len() < required {
                    return Err("Truncated BMP 16-bit pixel data".into());
                }
                for src_y in 0..height {
                    let src_row = &pixel_data[src_y * row_stride..src_y * row_stride + width * 2];
                    let dst_y = row_index(src_y);
                    let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                    for (src_px, dst_px) in src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(3))
                    {
                        let word = u16::from_le_bytes([src_px[0], src_px[1]]) as usize;
                        dst_px[0] = LUT5[(word >> 10) & 31];
                        dst_px[1] = LUT5[(word >> 5) & 31];
                        dst_px[2] = LUT5[word & 31];
                    }
                }
            }
            24 => {
                let row_stride = width
                    .checked_mul(3)
                    .ok_or("BMP 24-bit row size overflow")?
                    .div_ceil(4)
                    .checked_mul(4)
                    .ok_or("BMP 24-bit row stride overflow")?;
                let required = row_stride
                    .checked_mul(height)
                    .ok_or("BMP pixel data size overflow")?;
                if pixel_data.len() < required {
                    return Err("Truncated BMP 24-bit pixel data".into());
                }
                for src_y in 0..height {
                    let src_row = &pixel_data[src_y * row_stride..src_y * row_stride + width * 3];
                    let dst_y = row_index(src_y);
                    let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                    for (src_px, dst_px) in src_row.chunks_exact(3).zip(dst_row.chunks_exact_mut(3))
                    {
                        dst_px[0] = src_px[2];
                        dst_px[1] = src_px[1];
                        dst_px[2] = src_px[0];
                    }
                }
            }
            32 => {
                let row_stride = width.checked_mul(4).ok_or("BMP 32-bit stride overflow")?;
                let required = row_stride
                    .checked_mul(height)
                    .ok_or("BMP pixel data size overflow")?;
                if pixel_data.len() < required {
                    return Err("Truncated BMP 32-bit pixel data".into());
                }
                // Treat unmasked 32bpp BI_RGB as opaque XRGB; only composite alpha
                // when the DIB header declares an explicit alpha mask.
                let has_alpha = header.has_explicit_masks
                    && header.masks[3] != 0
                    && uses_alpha(&pixel_data[..required], 0xFF00_0000);
                for src_y in 0..height {
                    let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                    let dst_y = row_index(src_y);
                    let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                    if has_alpha {
                        composite_4bpp_row_over_white(src_row, dst_row, 2, 1, 0, 3);
                    } else {
                        for (src_px, dst_px) in
                            src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3))
                        {
                            dst_px[0] = src_px[2];
                            dst_px[1] = src_px[1];
                            dst_px[2] = src_px[0];
                        }
                    }
                }
            }
            bpp => return Err(format!("Unsupported BMP bit depth: {bpp}").into()),
        },
        BI_BITFIELDS | BI_ALPHABITFIELDS => {
            if !matches!(header.bits_per_pixel, 16 | 32) {
                return Err(format!(
                    "Unsupported BMP BI_BITFIELDS bit depth: {}",
                    header.bits_per_pixel
                )
                .into());
            }
            let [rm, gm, bm, mut am] = header.masks;
            let bytes_per_pixel = usize::from(header.bits_per_pixel) / 8;
            let row_stride = width
                .checked_mul(bytes_per_pixel)
                .ok_or("BMP bitfields row size overflow")?
                .div_ceil(4)
                .checked_mul(4)
                .ok_or("BMP bitfields row stride overflow")?;
            let required = row_stride
                .checked_mul(height)
                .ok_or("BMP pixel data size overflow")?;
            if pixel_data.len() < required {
                return Err("Truncated BMP bitfields pixel data".into());
            }
            if bytes_per_pixel == 4 && !uses_alpha(&pixel_data[..required], am) {
                am = 0;
            }
            let rc = ChannelMask::new(rm);
            let gc = ChannelMask::new(gm);
            let bc = ChannelMask::new(bm);
            let ac = ChannelMask::new(am);
            if bytes_per_pixel == 2 {
                if rm == 0xF800 && gm == 0x07E0 && bm == 0x001F && am == 0 {
                    for src_y in 0..height {
                        let src_row =
                            &pixel_data[src_y * row_stride..src_y * row_stride + width * 2];
                        let dst_y = row_index(src_y);
                        let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                        for (src_px, dst_px) in
                            src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(3))
                        {
                            let word = u16::from_le_bytes([src_px[0], src_px[1]]) as usize;
                            dst_px[0] = LUT5[word >> 11];
                            dst_px[1] = LUT6[(word >> 5) & 63];
                            dst_px[2] = LUT5[word & 31];
                        }
                    }
                } else if rm == 0x7C00 && gm == 0x03E0 && bm == 0x001F && am == 0 {
                    for src_y in 0..height {
                        let src_row =
                            &pixel_data[src_y * row_stride..src_y * row_stride + width * 2];
                        let dst_y = row_index(src_y);
                        let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                        for (src_px, dst_px) in
                            src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(3))
                        {
                            let word = u16::from_le_bytes([src_px[0], src_px[1]]) as usize;
                            dst_px[0] = LUT5[(word >> 10) & 31];
                            dst_px[1] = LUT5[(word >> 5) & 31];
                            dst_px[2] = LUT5[word & 31];
                        }
                    }
                } else {
                    for src_y in 0..height {
                        let src_row =
                            &pixel_data[src_y * row_stride..src_y * row_stride + width * 2];
                        let dst_y = row_index(src_y);
                        let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                        for (src_px, dst_px) in
                            src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(3))
                        {
                            let word = u32::from(u16::from_le_bytes([src_px[0], src_px[1]]));
                            let r = rc.extract(word);
                            let g = gc.extract(word);
                            let b = bc.extract(word);
                            if am != 0 {
                                let a = ac.extract(word);
                                dst_px[0] = composite_channel_over_white(r, a);
                                dst_px[1] = composite_channel_over_white(g, a);
                                dst_px[2] = composite_channel_over_white(b, a);
                            } else {
                                dst_px[0] = r;
                                dst_px[1] = g;
                                dst_px[2] = b;
                            }
                        }
                    }
                }
            } else if let (Some(ri), Some(gi), Some(bi)) =
                (rc.byte_lane(), gc.byte_lane(), bc.byte_lane())
            {
                if am == 0 {
                    for src_y in 0..height {
                        let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                        let dst_y = row_index(src_y);
                        let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                        for (src_px, dst_px) in
                            src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3))
                        {
                            dst_px[0] = src_px[ri];
                            dst_px[1] = src_px[gi];
                            dst_px[2] = src_px[bi];
                        }
                    }
                } else if let Some(ai) = ac.byte_lane() {
                    for src_y in 0..height {
                        let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                        let dst_y = row_index(src_y);
                        let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                        composite_4bpp_row_over_white(src_row, dst_row, ri, gi, bi, ai);
                    }
                } else {
                    for src_y in 0..height {
                        let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                        let dst_y = row_index(src_y);
                        let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                        for (src_px, dst_px) in
                            src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3))
                        {
                            let word =
                                u32::from_le_bytes([src_px[0], src_px[1], src_px[2], src_px[3]]);
                            let a = ac.extract(word);
                            dst_px[0] = composite_channel_over_white(src_px[ri], a);
                            dst_px[1] = composite_channel_over_white(src_px[gi], a);
                            dst_px[2] = composite_channel_over_white(src_px[bi], a);
                        }
                    }
                }
            } else {
                for src_y in 0..height {
                    let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                    let dst_y = row_index(src_y);
                    let dst_row = &mut rgb[dst_y * width * 3..(dst_y + 1) * width * 3];
                    for (src_px, dst_px) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3))
                    {
                        let word = u32::from_le_bytes([src_px[0], src_px[1], src_px[2], src_px[3]]);
                        let r = rc.extract(word);
                        let g = gc.extract(word);
                        let b = bc.extract(word);
                        if am != 0 {
                            let a = ac.extract(word);
                            dst_px[0] = composite_channel_over_white(r, a);
                            dst_px[1] = composite_channel_over_white(g, a);
                            dst_px[2] = composite_channel_over_white(b, a);
                        } else {
                            dst_px[0] = r;
                            dst_px[1] = g;
                            dst_px[2] = b;
                        }
                    }
                }
            }
        }
        BI_RLE8 if header.bits_per_pixel == 8 => {
            let palette = read_palette(bytes, &header)?;
            decode_rle(
                pixel_data,
                width,
                height,
                header.top_down,
                &palette,
                false,
                &mut rgb,
            )?;
        }
        BI_RLE4 if header.bits_per_pixel == 4 => {
            let palette = read_palette(bytes, &header)?;
            decode_rle(
                pixel_data,
                width,
                height,
                header.top_down,
                &palette,
                true,
                &mut rgb,
            )?;
        }
        compression => {
            return Err(format!("Unsupported BMP compression mode: {compression}").into());
        }
    }

    let icc_profile = header
        .icc_profile_range
        .map(|(start, end)| bytes[start..end].to_vec());

    Ok(DecodedRaster {
        width: header.width,
        height: header.height,
        rgb,
        dpi: header.dpi,
        orientation: 1,
        icc_profile,
    })
}

fn read_palette(bytes: &[u8], header: &BmpHeader) -> Result<Vec<[u8; 3]>> {
    let palette_start = BMP_FILE_HEADER_LEN + header.dib_size;
    let entry_size = header.palette_entry_size;
    let available = header.pixel_offset.saturating_sub(palette_start) / entry_size;
    let count = header.palette_count.min(available).min(256);
    if count == 0 {
        return Err("BMP indexed image has no color palette".into());
    }
    let mut palette = Vec::with_capacity(count);
    for i in 0..count {
        let base = palette_start + i * entry_size;
        palette.push([bytes[base + 2], bytes[base + 1], bytes[base]]);
    }
    Ok(palette)
}

fn decode_rle(
    data: &[u8],
    width: usize,
    height: usize,
    top_down: bool,
    palette: &[[u8; 3]],
    four_bit: bool,
    rgb: &mut [u8],
) -> Result<()> {
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;
    let mut set_px = |px: usize, py: usize, idx: usize| {
        if px < width && py < height {
            let dst_y = if top_down { py } else { height - 1 - py };
            let off = (dst_y * width + px) * 3;
            let color = palette.get(idx).copied().unwrap_or([0, 0, 0]);
            rgb[off..off + 3].copy_from_slice(&color);
        }
    };

    while pos + 1 < data.len() {
        let count = usize::from(data[pos]);
        let value = data[pos + 1];
        pos += 2;
        if count > 0 {
            if four_bit {
                let hi = usize::from(value >> 4);
                let lo = usize::from(value & 0x0f);
                for i in 0..count {
                    set_px(x, y, if i & 1 == 0 { hi } else { lo });
                    x += 1;
                }
            } else {
                let idx = usize::from(value);
                for _ in 0..count {
                    set_px(x, y, idx);
                    x += 1;
                }
            }
        } else {
            match value {
                0 => {
                    x = 0;
                    y += 1;
                }
                1 => return Ok(()),
                2 => {
                    if pos + 1 >= data.len() {
                        return Err("Truncated BMP RLE delta".into());
                    }
                    x = x.saturating_add(usize::from(data[pos]));
                    y = y.saturating_add(usize::from(data[pos + 1]));
                    pos += 2;
                }
                literal => {
                    let lit = usize::from(literal);
                    let byte_len = if four_bit { lit.div_ceil(2) } else { lit };
                    let padded_len = byte_len + (byte_len & 1);
                    if pos + padded_len > data.len() {
                        return Err("Truncated BMP RLE literal run".into());
                    }
                    if four_bit {
                        for i in 0..lit {
                            let b = data[pos + (i >> 1)];
                            let idx = usize::from(if i & 1 == 0 { b >> 4 } else { b & 0x0f });
                            set_px(x, y, idx);
                            x += 1;
                        }
                    } else {
                        for i in 0..lit {
                            set_px(x, y, usize::from(data[pos + i]));
                            x += 1;
                        }
                    }
                    pos += padded_len;
                }
            }
        }
    }
    Err("Truncated BMP RLE stream: missing end-of-bitmap marker".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_24bit_bmp(width: u32, height: i32, pixels_bgr: &[u8]) -> Vec<u8> {
        let row_stride = (width as usize * 3).div_ceil(4) * 4;
        let pixel_size = row_stride * height.unsigned_abs() as usize;
        let file_size = 54 + pixel_size;
        let mut out = Vec::with_capacity(file_size);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(file_size as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(width as i32).to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(pixel_size as u32).to_le_bytes());
        // 300 DPI = 11811 pixels/meter
        out.extend_from_slice(&11811i32.to_le_bytes());
        out.extend_from_slice(&11811i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(pixels_bgr);
        out
    }

    #[test]
    fn decodes_bottom_up_24bit_bmp_and_extracts_dpi() {
        // 2x2: bottom row is red/green, top row is blue/white (padded to 8 bytes/row)
        let pixels = [
            0, 0, 255, 0, 255, 0, 0, 0, // y=1 (bottom)
            255, 0, 0, 255, 255, 255, 0, 0, // y=0 (top)
        ];
        let bmp = make_24bit_bmp(2, 2, &pixels);
        assert_eq!(read_bmp_dimensions(&bmp).unwrap(), (2, 2));
        let decoded = decode_bmp(&bmp, 100).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.dpi, Some((300, 300)));
        assert_eq!(
            decoded.rgb,
            vec![
                0, 0, 255, 255, 255, 255, // top row: blue, white
                255, 0, 0, 0, 255, 0, // bottom row: red, green
            ]
        );
    }

    /// One row of 32-bit pixels, blue-green-red-alpha, under a V4 header that declares alpha.
    fn make_v4_bmp(compression: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let offset = (BMP_FILE_HEADER_LEN + 108) as u32;
        let size = offset + 4 * pixels.len() as u32;
        let mut out = b"BM".to_vec();
        for value in [size, 0, offset, 108, pixels.len() as u32, 1] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        for value in [compression, 0, 0, 0, 0, 0] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for mask in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            out.extend_from_slice(&mask.to_le_bytes());
        }
        out.resize(offset as usize, 0);
        out.extend(pixels.iter().flatten());
        out
    }

    #[test]
    fn a_picture_whose_declared_alpha_is_all_zero_is_opaque() {
        for compression in [BI_RGB, BI_BITFIELDS] {
            let unused = make_v4_bmp(compression, &[[255, 0, 0, 0], [0, 0, 255, 0]]);
            assert_eq!(
                decode_bmp(&unused, 100).unwrap().rgb,
                [0, 0, 255, 255, 0, 0],
                "blue and red, compression {compression}"
            );
            // One pixel that uses it makes the other one transparent.
            let used = make_v4_bmp(compression, &[[255, 0, 0, 0], [0, 0, 255, 255]]);
            assert_eq!(
                decode_bmp(&used, 100).unwrap().rgb,
                [255, 255, 255, 255, 0, 0],
                "white and red, compression {compression}"
            );
        }
    }

    #[test]
    fn rejects_bmp_exceeding_pixel_limit_before_decoding() {
        let bmp = make_24bit_bmp(2, 2, &[0u8; 16]);
        assert!(decode_bmp(&bmp, 3).is_err());
    }

    #[test]
    fn extracts_bitmapv5_embedded_icc_profile() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/browser/image-combine-w01/bmp-24-v5-adobe-rgb.bmp");
        let bytes = std::fs::read(path).unwrap();
        let decoded = decode_bmp(&bytes, 1024).unwrap();
        assert_eq!((decoded.width, decoded.height), (24, 16));
        let icc = decoded
            .icc_profile
            .expect("expected BITMAPV5 embedded ICC profile");
        assert_eq!(icc.len(), 472);
        assert_eq!(icc.get(16..20), Some(b"RGB ".as_slice()));
        assert_eq!(icc.get(36..40), Some(b"acsp".as_slice()));
    }
}
